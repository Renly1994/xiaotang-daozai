//! 雷蛇 2.4G 接收器。Synapse 运行时读它写下的日志，否则回退到 HID 查询。
//!
//! feature report 格式和事务号参考 HaloBattery（MIT）与 OpenRazer 的
//! razer_attr_read_charge_level()。
//! https://github.com/HeyOkay/HaloBattery/blob/15a73ac4d88435a77b0060b28171733a43dab06/providers/razer.py
//! 完整许可声明见 THIRD_PARTY_NOTICES.txt。
use super::{synapse_log, usb_hid, Duration, Handle, Instant, NativeRead};

pub(super) fn read(instance: &str, keyboard: bool) -> NativeRead {
    let id = instance.strip_prefix("usb:").unwrap_or(instance);
    if let Some((name, battery)) = synapse_log::read(if keyboard { "KEYBOARD" } else { "MOUSE" }) {
        return NativeRead {
            battery: Some(battery),
            device_name: Some(name),
            ambiguous: false,
        };
    }
    // 没有在线设备时回到接收器自己的名称，不沿用上一次读到的设备。
    let battery = usb_hid::razer_feature(id).and_then(|mut handle| {
        let tx = if keyboard { 0x9f } else { 0x1f };
        let raw = query(&mut handle, tx, 0x80)?;
        let charging = query(&mut handle, tx, 0x84).map(|v| v != 0);
        Some((((raw as u16 * 100 + 127) / 255) as u8, charging))
    });
    NativeRead {
        battery,
        device_name: None,
        ambiguous: true,
    }
}

fn query(handle: &mut Handle, tx: u8, cmd: u8) -> Option<u8> {
    let mut report = [0u8; 91];
    report[2] = tx;
    report[6..9].copy_from_slice(&[2, 7, cmd]);
    // 报告长度字段和命令的异或校验；其余载荷全为零。
    report[89] = 2 ^ 7 ^ cmd;
    let deadline = Instant::now() + Duration::from_millis(300);
    if !handle.set_feature(&report, deadline) {
        return None;
    }
    for _ in 0..6 {
        std::thread::sleep(Duration::from_millis(12));
        let reply = handle.get_feature(0, deadline)?;
        if let Some(value) = parse(&reply, tx, cmd) {
            return Some(value);
        }
    }
    None
}

fn parse(reply: &[u8], tx: u8, cmd: u8) -> Option<u8> {
    if reply.len() != 91 || reply[..3] != [0, 2, tx] || reply[7..9] != [7, cmd] {
        return None;
    }
    Some(reply[10])
}

#[test]
fn rejects_rgb_software_replies() {
    let mut reply = [0; 91];
    reply[..3].copy_from_slice(&[0, 2, 0x9f]);
    reply[7..9].copy_from_slice(&[15, 3]);
    reply[10] = 128;
    assert_eq!(parse(&reply, 0x9f, 0x80), None);
    assert_eq!(parse(&reply, 0x1f, 0x80), None);
    reply[7..9].copy_from_slice(&[7, 128]);
    assert_eq!(parse(&reply, 0x9f, 0x80), Some(128));
    assert_eq!(parse(&reply, 0x1f, 0x80), None);
    reply[2] = 0x1f;
    assert_eq!(parse(&reply, 0x1f, 0x80), Some(128));
}
