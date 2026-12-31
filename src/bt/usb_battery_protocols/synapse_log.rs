//! 从 Synapse 的日志读取雷蛇设备的电量。
//!
//! 一只 HyperSpeed 接收器可以同时配对鼠标和多把键盘，而 Windows 只按接收器的
//! 标称型号上报名称，所以这里按日志里的设备类目（MOUSE、KEYBOARD）选设备，
//! 不按接收器名称对应。
//!
//! Synapse 运行时会不断轮询设备的 HID 通道，同一通道上的电量请求得不到应答。
//! Synapse 会把每台设备的电量写进本机日志，这里读日志，不和它争抢通道。
//! 日志只在数值变化时追加，每行同时带有变化后的 newValue 和变化前的 oldValue。

use regex::Regex;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

pub(super) type Sample = (u8, Option<bool>);
pub(super) type Named = (String, Sample);

/// 相对 %LOCALAPPDATA%。
const SYNAPSE_LOGS: &str = r"Razer\RazerAppEngine\User Data\Logs";
/// 日志超过这个时间没有更新，就不把里面的数值当作当前电量。
const MAX_AGE: Duration = Duration::from_secs(30 * 60);
const CACHE_FOR: Duration = Duration::from_secs(5);

/// 类目、设备名称、电量。按最近一次出现排列。
type Row = (String, String, Sample);

/// 该类目下最近有记录的在线设备。Synapse 没开、日志过期或没有在线设备时返回 None。
pub(super) fn read(category: &str) -> Option<Named> {
    static CACHE: Mutex<Option<(Instant, Vec<Row>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().ok()?;
    if cache
        .as_ref()
        .is_none_or(|(at, _)| at.elapsed() >= CACHE_FOR)
    {
        *cache = Some((Instant::now(), load()));
    }
    let (_, rows) = cache.as_ref()?;
    rows.iter()
        .rev()
        .find(|row| row.0 == category)
        .map(|(_, name, sample)| (name.clone(), *sample))
}

fn load() -> Vec<Row> {
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return Vec::new();
    };
    let mut files: Vec<_> = std::fs::read_dir(PathBuf::from(local).join(SYNAPSE_LOGS))
        .map(|dir| {
            dir.flatten()
                .filter_map(|entry| {
                    let name = entry.file_name().into_string().ok()?;
                    if !name.starts_with("background-manager") || !name.ends_with(".log") {
                        return None;
                    }
                    let meta = entry.metadata().ok()?;
                    let modified = meta.modified().ok()?;
                    (meta.is_file() && modified.elapsed().is_ok_and(|age| age <= MAX_AGE))
                        .then_some((modified, entry.path()))
                })
                .collect()
        })
        .unwrap_or_default();
    // 日志按五个文件轮转。从旧到新读最近修改的五份，后读到的记录覆盖先读到的。
    files.sort_unstable();
    let mut rows = Vec::new();
    for (_, path) in files.into_iter().rev().take(5).rev() {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        // 日志不保证是合法的 UTF-8。
        parse(&String::from_utf8_lossy(&bytes), &mut rows);
    }
    rows
}

fn parse(text: &str, rows: &mut Vec<Row>) {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""name"\s*:\s*\{\s*"en"\s*:\s*"([^"]{1,80})""#).unwrap());
    static CATEGORY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""category"\s*:\s*"([A-Z_]+)""#).unwrap());
    static POWER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""powerStatus"\s*:\s*(\{[^{}]*\})"#).unwrap());
    for line in text.lines().filter(|line| line.contains("powerStatus")) {
        // 同一行里的 oldValue 是变化前的状态。
        let current = line.split(",\"oldValue\"").next().unwrap_or_default();
        let plain = current.replace("\\\"", "\"");
        let names: Vec<_> = NAME.captures_iter(&plain).collect();
        for (index, name) in names.iter().enumerate() {
            let start = name.get(0).unwrap().start();
            let end = names
                .get(index + 1)
                .map_or(plain.len(), |next| next.get(0).unwrap().start());
            // 一条记录从设备名称开始，到下一台设备的名称之前结束。
            let record = &plain[start..end];
            let name = name.get(1).unwrap().as_str();
            let Some(category) = CATEGORY.captures(record).and_then(|m| m.get(1)) else {
                continue;
            };
            // 以这台设备的最新记录为准，即使它已经不带可用电量。
            rows.retain(|row| row.1 != name);
            let Some(power) = POWER.captures(record) else {
                continue;
            };
            let Ok(power) = serde_json::from_str::<serde_json::Value>(&power[1]) else {
                continue;
            };
            let Some(level) = power["level"].as_u64().filter(|&level| level <= 100) else {
                continue;
            };
            let state = power["chargingStatus"].as_str().unwrap_or_default();
            // 设备关机或休眠时 Synapse 写入 off，并保留上一次的电量。
            if state.eq_ignore_ascii_case("off") {
                continue;
            }
            let charging = state.to_ascii_lowercase().starts_with("charging");
            rows.push((
                category.as_str().to_string(),
                name.to_string(),
                (level as u8, Some(charging)),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick<'a>(rows: &'a [Row], category: &str) -> Option<(&'a str, Sample)> {
        rows.iter()
            .rev()
            .find(|row| row.0 == category)
            .map(|(_, name, sample)| (name.as_str(), *sample))
    }

    #[test]
    fn keeps_the_latest_online_device_of_each_category() {
        // 字段顺序与拼写取自 Synapse 日志，数值已替换。
        let mut rows = Vec::new();
        parse(
            r#"prefix {"newValue":"[{\"name\":{\"en\":\"Razer Deathadder V3 Pro\"},\"category\":\"MOUSE\",\"powerStatus\":{\"chargingStatus\":\"NoCharge_BatteryFull\",\"level\":52}}]","oldValue":"[]"}
{"name":{"en":"Razer Pro Type Ergo"},"category":"KEYBOARD","powerStatus":{"chargingStatus":"off","level":0}}
{"name":{"en":"Razer BlackWidow V4 Mini Hyperspeed"},"category":"KEYBOARD","powerStatus":{"chargingStatus":"NoCharge_BatteryFull","level":84}}
{"name":{"en":"Razer Deathadder V3 Pro"},"category":"MOUSE","powerStatus":{"chargingStatus":"off","level":52}},"oldValue":"ignored""#,
            &mut rows,
        );
        // 一只接收器可以配对多台设备；关机的那台不显示，也不沿用它的电量。
        assert_eq!(
            pick(&rows, "KEYBOARD"),
            Some(("Razer BlackWidow V4 Mini Hyperspeed", (84, Some(false))))
        );
        assert_eq!(pick(&rows, "MOUSE"), None);
        assert_eq!(pick(&rows, "HEADSET"), None);

        parse(
            r#"{"name":{"en":"Razer Deathadder V3 Pro"},"category":"MOUSE","powerStatus":{"chargingStatus":"Charging","level":60}}
{"name":{"en":"Razer Pro Type Ergo"},"category":"KEYBOARD","powerStatus":{"chargingStatus":"Charging","level":50}}"#,
            &mut rows,
        );
        assert_eq!(
            pick(&rows, "MOUSE"),
            Some(("Razer Deathadder V3 Pro", (60, Some(true))))
        );
        // 同一类目有多台在线设备时，取最近有记录的一台。
        assert_eq!(
            pick(&rows, "KEYBOARD"),
            Some(("Razer Pro Type Ergo", (50, Some(true))))
        );
    }

    #[test]
    fn drops_a_device_whose_latest_record_has_no_usable_level() {
        let mut rows = Vec::new();
        parse(
            r#"{"name":{"en":"Razer BlackWidow V4 Mini Hyperspeed"},"category":"KEYBOARD","powerStatus":{"level":42}}"#,
            &mut rows,
        );
        assert_eq!(
            pick(&rows, "KEYBOARD"),
            Some(("Razer BlackWidow V4 Mini Hyperspeed", (42, Some(false))))
        );
        for latest in [
            r#"{"name":{"en":"Razer BlackWidow V4 Mini Hyperspeed"},"category":"KEYBOARD","powerStatus":{"level":101}}"#,
            r#"{"name":{"en":"Razer BlackWidow V4 Mini Hyperspeed"},"category":"KEYBOARD","powerStatus":{"chargingStatus":"NoCharge_BatteryFull"}}"#,
        ] {
            parse(latest, &mut rows);
            assert_eq!(pick(&rows, "KEYBOARD"), None);
        }
        parse(
            r#"{"name":{"en":"Razer Basilisk V3"},"category":"MOUSE","powerStatus":{"chargingStatus":"NoCharge_BatteryFull","level":0}}"#,
            &mut rows,
        );
        assert_eq!(
            pick(&rows, "MOUSE"),
            Some(("Razer Basilisk V3", (0, Some(false))))
        );
    }
}
