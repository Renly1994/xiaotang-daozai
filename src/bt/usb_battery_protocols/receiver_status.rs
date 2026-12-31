//! 限定到已核对过的物理接收器、厂商接口和报告，只读取设备状态。
use super::{usb_hid, BatteryProtocol, Handle};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

type Level = (u8, Option<bool>);

pub(super) fn read(instance: &str, protocol: BatteryProtocol) -> Option<Level> {
    use BatteryProtocol::*;
    let usb = instance.strip_prefix("usb:")?;
    let hardware = usb.strip_prefix("USB\\")?.split_once('\\')?.0;
    let product = || super::super::receivers::usb_product_name(usb).map(|s| s.trim().to_ascii_lowercase());
    let (mi, page, usage, len, input, output) = match (hardware, protocol) {
        ("VID_25A7&PID_FA7C", AresonFa7c) => return read_fa7c(instance, &product()?),
        ("VID_24AE&PID_1473", RapooVt9MaxV2) => (1, 0xff00, 2, 19, 7, None),
        ("VID_089D&PID_062F", AulaSc580) => (2, 0xff02, 0, 33, 0, Some(0)),
        ("VID_38A6&PID_28FD", AulaL9) if product()? == "aula receiver" =>
            (2, 0xffa8, 2, 64, 0x0a, Some(0x0b)),
        ("VID_1A2C&PID_8FFF", MachenikeM721) if super::super::receivers::m721_product(&product()?) =>
            (0, 0xff02, 2, 65, 0, Some(0)),
        ("VID_38B1&PID_3419", IkfV11) => (4, 0xff00, 1, 64, 3, Some(2)),
        ("VID_3654&PID_5055", ZhuAudioZg4) if product()? == "zhuaudio zg4" =>
            (4, 0xff05, 1, 64, 0xce, Some(0xcd)),
        ("VID_3837&PID_1015", MchoseK87V3)
            if product()?.trim_end_matches(" 2.4g") == "mchose k87 v3" =>
            (2, 0xff80, 1, 64, 0x4d, Some(0x4d)),
        _ => return None,
    };
    let mut controls = usb_hid::collections(instance).into_iter()
        .filter(|c| (c.usage_page, c.usage) == (page, usage));
    let control = controls.next()?;
    if controls.next().is_some() || control.interface != Some(mi)
        || control.input_len != len || !control.supports_report(input, false) {
        return None;
    }
    let deadline = Instant::now() + Duration::from_millis(1200);
    let Some(output) = output else {
        // 雷柏只监听 07 上报，不能向鼠标发送主动探测。
        return receive(&mut control.open_read_only()?, deadline, rapoo);
    };
    if control.output_len != len || !control.supports_report(output, true) { return None; }
    let mut handle = control.open()?;
    match protocol {
        AulaL9 => {
            if !handle.write(&[0x0b, 0xd0], deadline) || !receive(&mut handle, deadline, l9_online)? { return None; }
            if !handle.write(&[0x0b, 0x81], deadline) { return None; }
            receive(&mut handle, deadline, l9)
        }
        MachenikeM721 => {
            if !handle.write(&[0, 0xbb, 0xaa, 0x99, 0x88, 9, 0xfd], deadline) { return None; }
            receive(&mut handle, deadline, m721)
        }
        AulaSc580 => {
            if !handle.write(&[0, 0x30, 0, 1], deadline) { return None; }
            receive(&mut handle, deadline, aula)
        }
        IkfV11 => {
            if !handle.write(&[2, 0x55, 0x80, 0, 6, 0, 0xff, 0, 2, 0xfa, 0x0c, 0xaa], deadline) { return None; }
            receive(&mut handle, deadline, ikf)
        }
        ZhuAudioZg4 => {
            // 先确认接收器在线，再只读属性 07。两个 FF02 集合均不参与收发。
            if !handle.write(&[0xcd, 7, 0xaa, 0x5a, 0xcc, 0x80, 0x51, 1, 2], deadline) { return None; }
            receive(&mut handle, deadline, |r| zg4_online(r).then_some(()))?;
            static SEQUENCE: AtomicU8 = AtomicU8::new(1);
            let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
            if !handle.write(&[0xcd, 0xee, 0x80, 0, 6, 0, 0xff, seq, 2, 0xfe, 7, 0xaa], deadline) { return None; }
            receive(&mut handle, deadline, |r| zg4(r, seq))
        }
        MchoseK87V3 => {
            if !handle.write(&[0x4d, 1, 1, 0, 0, 9, 0, 0, 8], deadline) { return None; }
            receive(&mut handle, deadline, k87)
        }
        _ => None,
    }
}

fn receive<T>(handle: &mut Handle, deadline: Instant, parse: impl Fn(&[u8]) -> Option<T>) -> Option<T> {
    for _ in 0..16 {
        if let Some(result) = parse(&handle.read(deadline)?) { return Some(result); }
    }
    None
}

// AJ199 的查询与回包位于不同集合。只读 GetPower，不使用共用 ID 推断厂牌。
// https://github.com/Renly1994/xiaotang-daozai-plugins/issues/533
// https://github.com/krisgfx9/Wireless-Device-Battery-Monitor/blob/main/docs/areson.md
fn read_fa7c(instance: &str, product: &str) -> Option<Level> {
    let controls = usb_hid::collections(instance);
    let usages: Vec<_> = controls.iter().map(|c| (c.interface, c.usage_page, c.usage)).collect();
    if !super::super::usb_battery::fa7c_supported(product, &usages, false) { return None; }
    let find = |page| {
        let mut matching = controls.iter().filter(|c| c.usage_page == page);
        let first = matching.next()?;
        matching.next().is_none().then_some(first)
    };
    let input = find(0xff01)?;
    let feature = find(0xff02)?;
    if input.input_len != 17 || feature.feature_len != 17
        || !input.supports_report(9, false) || !feature.supports_feature(8)
        || find(0xff03)?.input_len != 8 || find(0xff04)?.feature_len != 8 { return None; }
    let mut reply = input.open_read_only()?;
    let deadline = Instant::now() + Duration::from_millis(1200);
    let mut request = [0; 17];
    request[0] = 8;
    request[1] = 4;
    request[16] = 0x49;
    if !feature.open()?.set_feature(&request, deadline) { return None; }
    receive(&mut reply, deadline, fa7c)
}

fn fa7c(r: &[u8]) -> Option<Level> {
    // FA7C 直接返回百分比，不能套用 FA07 的十档换算。
    if r.len() != 17 || r[..6] != [9, 4, 0, 0, 0, 2] || !(1..=100).contains(&r[6])
        || r[7] > 1 || r.iter().copied().fold(0u8, u8::wrapping_add) != 0x55 { return None; }
    Some((r[6], Some(r[7] == 1)))
}

// https://github.com/evren-oct/vigil-watt/blob/main/docs/hardware/brands/aula.md
// L9 Ultra 只用 FFA8:0002。先确认链路，再接受 81 的电量页。
fn l9_online(r: &[u8]) -> Option<bool> {
    if r.len() != 64 || !r.starts_with(&[0x0a, 0xd0]) || r[3] != 0 || r[4] > 1 { return None; }
    Some(r[4] == 1)
}

fn l9(r: &[u8]) -> Option<Level> {
    if r.len() != 64 || !r.starts_with(&[0x0a, 0x81]) || r[3] != 0
        || r[17] > 1 || !(1..=100).contains(&r[18]) { return None; }
    Some((r[18], Some(r[17] == 1)))
}

// https://github.com/MoFeng2223/BrimDeck/blob/3c2494d9/src/BrimDeck.Core/Brands/Shinetek.cs
// 只接受 2.4G 在线回复，排除键盘的 0E 主动上报。鼠标充电标志尚未核实。
fn m721(r: &[u8]) -> Option<Level> {
    if r.len() != 65 || !r.starts_with(&[0, 0xaa, 0x55, 0xcc, 0x33])
        || r[5] == 0x0e || r[7] != 1 || !(1..=100).contains(&r[6]) { return None; }
    Some((r[6], None))
}

// https://github.com/krisgfx9/Wireless-Device-Battery-Monitor/blob/main/docs/rapoo.md
fn rapoo(r: &[u8]) -> Option<Level> {
    if r.len() != 19 || r[0] != 7 || r[1] & 15 != 0 || !matches!(r[7], 1..=3) || r[8] > 100 {
        return None;
    }
    Some((r[8], Some(r[7] != 1)))
}

// https://github.com/krisgfx9/Wireless-Device-Battery-Monitor/blob/main/tests/aula_sc580_test.cpp
fn aula(r: &[u8]) -> Option<Level> {
    // 仅接受 M137。充电过程中固件固定返回 100，不将其当成真实百分比。
    if r.len() != 33 || !r.starts_with(b"\x00\x30\x00\x01\x0bM137")
        || r[5..32].iter().copied().fold(0u8, u8::wrapping_add) != r[32]
        || !matches!((r[13], r[14]), (0, 1..=100) | (2, 100)) { return None; }
    Some((r[14], Some(false)))
}

// https://github.com/krisgfx9/Wireless-Device-Battery-Monitor/blob/main/docs/ikf.md
fn ikf(r: &[u8]) -> Option<Level> {
    if r.len() != 64 || !r.starts_with(&[3, 0x55, 0x80, 0, 8, 0, 0xff, 0, 4, 0x0c])
        || r[13] != 0xaa || !(1..=100).contains(&r[10]) { return None; }
    Some((r[10], None))
}

// https://github.com/wushuai0802/myfinder-device-battery/blob/main/docs/zhuaudio-zg4.md
fn zg4_online(r: &[u8]) -> bool {
    // 只接受实测的 02 在线回复，连同帧长、校验值及补零一起匹配。
    r.len() == 64 && r.starts_with(&[0xce, 9, 0xaa, 0xcc, 0, 2, 0xc0, 0xa0, 2, 1])
        && r[10..].iter().all(|&b| b == 0)
}

fn zg4(r: &[u8], seq: u8) -> Option<Level> {
    if r.len() != 64 || r[0] != 0xce || !matches!(r[1], 0xee | 0xea)
        || r[2..10] != [0x80, 0, 8, 0, 0xff, seq, 4, 7] || r[13] != 0xaa
        || r[14..].iter().any(|&b| b != 0) { return None; }
    let level = r[10] & 0x7f;
    (1..=100).contains(&level).then_some((level, Some(r[10] & 0x80 != 0)))
}

// https://github.com/Renly1994/xiaotang-daozai/issues/667#issuecomment-8214488398
fn k87(r: &[u8]) -> Option<Level> {
    if r.len() != 64 || !r.starts_with(&[0x4d, 1, 1, 20, 0, 9, 0, 0, 0x37, 0x38, 0x23, 0x20])
        || r[2..=28].iter().fold(0, |a, b| a ^ b) != 0 || r[29..].iter().any(|&b| b != 0)
        || r[18] == 0 || r[19] > 1 || !(1..=100).contains(&r[20]) { return None; }
    Some((r[20], Some(r[19] == 1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fa7c_requires_the_matching_power_frame_and_uses_direct_percent() {
        fn seal(mut frame: [u8; 17]) -> [u8; 17] {
            frame[16] = frame[..16].iter().fold(0x55u8, |left, &v| left.wrapping_sub(v));
            frame
        }
        let mut frame = [0; 17];
        frame[..8].copy_from_slice(&[9, 4, 0, 0, 0, 2, 8, 0]);
        assert_eq!(fa7c(&seal(frame)), Some((8, Some(false))));
        frame[6] = 100;
        frame[7] = 1;
        assert_eq!(fa7c(&seal(frame)), Some((100, Some(true))));
        assert_eq!(fa7c(&frame[..16]), None);
        assert_eq!(fa7c(&frame), None);
        for (field, value) in [(0, 8), (1, 3), (2, 1), (3, 1), (4, 1), (5, 1), (6, 0), (6, 101), (7, 2)] {
            let mut wrong = frame;
            wrong[field] = value;
            assert_eq!(fa7c(&seal(wrong)), None, "{field}={value}");
        }
    }

    #[test]
    fn l9_checks_online_status_before_taking_the_battery_frame() {
        let mut status = [0; 64];
        status[..5].copy_from_slice(&[0x0a, 0xd0, 2, 0, 1]);
        assert_eq!(l9_online(&status), Some(true));
        assert_eq!(l9(&status), None);
        status[4] = 0;
        assert_eq!(l9_online(&status), Some(false));
        status[4] = 2;
        assert_eq!(l9_online(&status), None);
        status[..5].copy_from_slice(&[0x0a, 0x81, 47, 0, 5]);
        status[18] = 71;
        assert_eq!(l9(&status), Some((71, Some(false))));
        status[17] = 1;
        assert_eq!(l9(&status), Some((71, Some(true))));
        assert_eq!(l9(&status[..19]), None);
        for (i, bad) in [(0, 0x0b), (1, 0x85), (3, 1), (17, 2), (18, 0), (18, 101)] {
            let mut other = status;
            other[i] = bad;
            assert_eq!(l9(&other), None);
        }
    }

    #[test]
    fn m721_rejects_the_keyboard_broadcast_or_a_disconnected_mouse() {
        let mut r = [0; 65];
        r[..8].copy_from_slice(&[0, 0xaa, 0x55, 0xcc, 0x33, 0xfd, 66, 1]);
        assert_eq!(m721(&r), Some((66, None)));
        assert_eq!(m721(&r[..9]), None);
        for (i, bad) in [(0, 1), (1, 0xbb), (5, 0x0e), (6, 0), (6, 101), (7, 0), (7, 3)] {
            let mut other = r;
            other[i] = bad;
            assert_eq!(m721(&other), None);
        }
    }

    #[test]
    fn vt9_only_accepts_complete_wireless_status_reports() {
        let mut r = [7, 0x20, 3, 0x20, 3, 0x20, 3, 1, 25, 0, 4, 0x84, 0, 0x17, 0x46, 0, 2, 3, 0xbc];
        assert_eq!(rapoo(&r), Some((25, Some(false))));
        r[7] = 2;
        assert_eq!(rapoo(&r), Some((25, Some(true))));
        assert!(rapoo(&r[..9]).is_none());
        for (i, bad) in [(0, 0xbb), (1, 0x22), (7, 0), (8, 101)] {
            let mut other = r;
            other[i] = bad;
            assert!(rapoo(&other).is_none());
        }
    }

    #[test]
    fn sc580_rejects_other_models_sleep_echo_and_fake_full_charge() {
        let mut r = [0; 33];
        r[1..16].copy_from_slice(&[0x30, 0, 1, 11, b'M', b'1', b'3', b'7', 1, 0x16, 0x11, 0xaa, 0, 90, 1]);
        r[32] = 0x15;
        assert_eq!(aula(&r), Some((90, Some(false))));
        assert!(aula(&r[..32]).is_none());
        for (i, bad) in [(2, 2), (6, b'2'), (13, 1), (14, 0), (14, 101)] {
            let mut other = r;
            other[i] = bad;
            other[32] = other[5..32].iter().copied().fold(0u8, u8::wrapping_add);
            assert!(aula(&other).is_none());
        }
        r[32] ^= 1;
        assert!(aula(&r).is_none());
        assert!(aula(&[0; 33]).is_none());
    }

    #[test]
    fn headset_status_rejects_echo_stale_counter_wrong_item_and_missing_level() {
        let mut r = [0; 64];
        r[..14].copy_from_slice(&[3, 0x55, 0x80, 0, 8, 0, 0xff, 0, 4, 0x0c, 90, 0, 0, 0xaa]);
        assert_eq!(ikf(&r), Some((90, None)));
        assert!(ikf(&r[..14]).is_none());
        for (i, bad) in [(0, 2), (4, 5), (9, 0xfe), (10, 0), (10, 101), (13, 0)] {
            let mut other = r;
            other[i] = bad;
            assert!(ikf(&other).is_none());
        }
        r[..14].copy_from_slice(&[0xce, 0xea, 0x80, 0, 8, 0, 0xff, 9, 4, 7, 50, 0, 0, 0xaa]);
        assert_eq!(zg4(&r, 9), Some((50, Some(false))));
        r[1] = 0xee;
        r[10] |= 0x80;
        assert_eq!(zg4(&r, 9), Some((50, Some(true))));
        assert!(zg4(&r, 8).is_none());
        for (i, bad) in [(0, 0xcd), (1, 0x55), (2, 0), (4, 7), (9, 0xfe), (10, 0), (10, 127), (63, 1)] {
            let mut other = r;
            other[i] = bad;
            assert!(zg4(&other, 9).is_none());
        }
        let mut online = [0; 64];
        online[..10].copy_from_slice(&[0xce, 9, 0xaa, 0xcc, 0, 2, 0xc0, 0xa0, 2, 1]);
        assert!(zg4_online(&online));
        online[6] ^= 1;
        assert!(!zg4_online(&online));
        online[9] = 0;
        assert!(!zg4_online(&online));
    }

    #[test]
    fn k87_v3_requires_the_right_device_page_and_checksum() {
        // #667 中的 K87 V3 原机样本，Windows 的固定长度报告在末尾补零。
        let mut packet = [0; 64];
        packet[..29].copy_from_slice(&[0x4d,1,1,0x14,0,9,0,0,0x37,0x38,0x23,0x20,3,2,0,0,
            0,0x10,2,0,0x5f,0,0x0c,0xe4,0,0xd5,0x6a,0x6c,0x67]);
        assert_eq!(k87(&packet), Some((95, Some(false))));
        for (i, bad) in [(5, 7), (10, 0x29), (18, 0), (19, 3), (20, 0), (20, 101), (63, 1)] {
            let mut other = packet;
            other[i] = bad;
            other[28] = other[2..28].iter().fold(0, |a, b| a ^ b);
            assert!(k87(&other).is_none());
        }
        packet[28] ^= 1;
        assert!(k87(&packet).is_none());
    }
}
