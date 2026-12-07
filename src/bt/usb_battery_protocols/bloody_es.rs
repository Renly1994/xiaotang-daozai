//! 血手幽灵（Bloody）2.4G 接收器的只读电量查询。
//!
//! 协议由本机抓包与客户端 IL 反汇编还原：在 `usage_page 0xff02` 的 9 字节
//! Feature 集合上发送一次「软件就绪」握手，设备随后在 `usage_page 0xff01`
//! 的 8 字节输入集合上回送状态帧；`0x56` 帧的第 2 字节为电量，第 3 字节
//! 为非零时表示正在充电。

use super::super::usb_hid;
use std::{
    thread,
    time::{Duration, Instant},
};

/// 软件就绪握手。Windows 给无编号报告在首字节补 0，故为 9 字节。
const SOFTWARE_READY: [u8; 9] = [0x00, 0x80, 0xdd, 0x00, 0x00, 0x00, 0x00, 0x00, 0xa2];
/// 状态通道的报告号与电量帧类型。
const REPORT_ID: u8 = 0x06;
const BATTERY_FRAME: u8 = 0x56;

pub(super) fn read(instance: &str) -> Option<(u8, Option<bool>)> {
    let collections = usb_hid::collections(instance);

    let mut controls = collections
        .iter()
        .filter(|c| c.usage_page == 0xff02 && c.feature_len == 9);
    let control = controls.next()?;
    if controls.next().is_some() {
        return None;
    }

    let mut statuses = collections
        .iter()
        .filter(|c| c.usage_page == 0xff01 && c.input_len == 8);
    let status = statuses.next()?;
    if statuses.next().is_some() {
        return None;
    }

    let deadline = Instant::now() + Duration::from_millis(1200);
    let mut control = control.open()?;
    if !control.set_feature(&SOFTWARE_READY, deadline) {
        return None;
    }

    let mut status = status.open_read_only()?;
    for _ in 0..24 {
        if Instant::now() + Duration::from_millis(50) >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(20));
        let Some(frame) = status.read(deadline) else {
            return None;
        };
        if let Some(reading) = parse_frame(&frame) {
            return Some(reading);
        }
    }
    None
}

fn parse_frame(frame: &[u8]) -> Option<(u8, Option<bool>)> {
    // Windows 给无编号报告在首字节补 0；带报告号时首字节为 0x06。
    let payload = frame.strip_prefix(&[REPORT_ID]).unwrap_or(frame);
    match payload {
        [BATTERY_FRAME, level @ 0..=100, charging, ..] => Some((*level, Some(*charging != 0))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_frame_accepts_charging_flag_and_real_zero() {
        // 本机实测：06 56 55 00 … 对应 85%、未充电。
        assert_eq!(
            parse_frame(&[0x06, 0x56, 85, 0, 0, 0, 0, 0]),
            Some((85, Some(false)))
        );
        assert_eq!(
            parse_frame(&[0x06, 0x56, 0, 1, 0, 0, 0, 0]),
            Some((0, Some(true)))
        );
    }

    #[test]
    fn unrelated_and_out_of_range_frames_are_ignored() {
        assert_eq!(parse_frame(&[0x06, 0x57, 0, 0x4d, 0, 0, 0, 0]), None);
        assert_eq!(parse_frame(&[0x06, 0x55, 0xcc, 0, 0, 0, 0, 0]), None);
        assert_eq!(parse_frame(&[0x06, 0x56, 101, 0, 0, 0, 0, 0]), None);
        assert_eq!(parse_frame(&[0x06, 0x56]), None);
    }
}
