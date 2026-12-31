//! ROG Omni 的两个独立 HID 集合，共用物理接收器的查询锁和超时机制。
//! 报文格式和测试数据参考 https://github.com/phifogg/squire-gear/blob/main/protocol.json
use super::{usb_hid, Duration, Instant, NativeRead};

#[derive(Clone, Copy)]
enum Slot {
    Mouse,
    Keyboard,
}

impl Slot {
    fn request(self) -> (u16, [u8; 3]) {
        match self {
            Self::Mouse => (0xff01, [3, 0x12, 7]),
            Self::Keyboard => (0xff00, [2, 0x12, 1]),
        }
    }

    fn decode(self, report: &[u8]) -> Option<(u8, Option<bool>)> {
        let (_, [id, op, query]) = self.request();
        if report.len() != 64 || !report.starts_with(&[id, op, query, 0, 0]) {
            return None;
        }
        let (level, flag) = match self {
            Self::Mouse => (report[5], report[10]),
            // Falchion 的百分比在 11，其他已知型号在 6。未填的 11 不能覆盖有效值。
            Self::Keyboard => (match report[11] {
                0 | 0xff => report[6],
                percent => percent,
            }, report[9]),
        };
        // 请求回显和休眠鼠标都可能返回全零数据区。
        if level > 100 || flag > 1 || level == 0 && flag == 0 { return None; }
        Some((level, Some(flag == 1)))
    }

    fn query(self, collections: &[usb_hid::Collection]) -> Option<(u8, Option<bool>)> {
        let (page, request) = self.request();
        let mut candidates = collections.iter().filter(|c| {
            (c.interface, c.usage_page, c.usage) == (Some(2), page, 1)
                && (c.input_len, c.output_len) == (64, 64)
                && c.supports_report(request[0], true)
                && c.supports_report(request[0], false)
        });
        let collection = candidates.next()?;
        if candidates.next().is_some() {
            return None;
        }
        let mut handle = collection.open()?;
        let deadline = Instant::now() + Duration::from_millis(320);
        if !handle.write(&request, deadline) {
            return None;
        }
        // 空槽位或休眠时可能收到 FF AA，正常读数也可能紧随其后。
        while Instant::now() < deadline {
            if let Some(battery) = self.decode(&handle.read(deadline)?) {
                return Some(battery);
            }
        }
        None
    }
}

pub(super) fn read(instance: &str) -> NativeRead {
    let Some(serial) = instance.strip_prefix(r"usb:USB\VID_0B05&PID_1ACE\") else {
        return NativeRead::default();
    };
    if serial.is_empty() || serial.contains('\\') {
        return NativeRead::default();
    }
    let collections = usb_hid::collections(instance);
    NativeRead {
        battery: Slot::Mouse.query(&collections),
        paired_keyboard: Slot::Keyboard.query(&collections),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(prefix: &[u8]) -> [u8; 64] {
        let mut bytes = [0; 64];
        bytes[..prefix.len()].copy_from_slice(prefix);
        bytes
    }

    #[test]
    fn rog_omni_reports_are_slot_specific() {
        let mouse = report(&[3, 18, 7, 0, 0, 77, 2, 20, 0x6d, 0x0f, 0]);
        let keyboard = report(&[2, 18, 1, 0, 0, 0, 78, 2, 1, 1, 20, 78]);
        assert_eq!(Slot::Mouse.decode(&mouse), Some((77, Some(false))));
        assert_eq!(Slot::Keyboard.decode(&keyboard), Some((78, Some(true))));
        assert_eq!(Slot::Keyboard.decode(&mouse), None);
        assert_eq!(Slot::Mouse.decode(&keyboard), None);
        let fallback = report(&[2, 18, 1, 0, 0, 0, 52, 2, 1, 0, 20, 255]);
        assert_eq!(Slot::Keyboard.decode(&fallback), Some((52, Some(false))));
        let azoth = report(&[2, 18, 1, 0, 0, 0, 78, 2, 1, 0, 20, 0]);
        assert_eq!(Slot::Keyboard.decode(&azoth), Some((78, Some(false))));
        let falchion = report(&[2, 18, 1, 0, 0, 0, 7, 2, 1, 0, 20, 74]);
        assert_eq!(Slot::Keyboard.decode(&falchion), Some((74, Some(false))));
    }

    #[test]
    fn rog_omni_unavailable_and_truncated_are_not_empty_batteries() {
        assert_eq!(Slot::Mouse.decode(&report(&[3, 0xff, 0xaa])), None);
        assert_eq!(Slot::Mouse.decode(&[3, 18, 7, 0, 0, 55]), None);
        assert_eq!(Slot::Mouse.decode(&report(&[3, 18, 7, 0, 0, 101])), None);
        assert_eq!(Slot::Mouse.decode(&report(&[3, 18, 7, 1, 0, 55])), None);
        assert_eq!(Slot::Mouse.decode(&report(&[3, 18, 7, 0, 0, 0, 2, 20, 0, 0, 255])), None);
        assert_eq!(Slot::Mouse.decode(&report(&[3, 18, 7])), None);
        assert_eq!(Slot::Keyboard.decode(&report(&[2, 18, 1])), None);
        assert_eq!(Slot::Keyboard.decode(&report(&[2, 18, 1, 0, 0, 0, 0, 2, 1, 1])), Some((0, Some(true))));
    }
}
