//! Linux 桌面的 D-Bus 访问层：`mpris`（媒体播报）与 `bt::bluez`（蓝牙）共用一套调用与解析。
//!
//! 通道选型：
//! - 走 `gdbus` 命令行（GLib 自带，deepin 必有），不引入 C 依赖，也不动 vendored 编译环境；
//! - 一次调用一次 fork（十几毫秒），只用于慢变量轮询，不放进动画帧；
//! - GVariant 文本由本文件的解析器还原成 `Value`，纯逻辑，单元测试可完整覆盖。
//!
//! 边界：这条路只能“调方法、读属性”。需要往总线上**注册对象**的（托盘 StatusNotifierItem、
//! DBusMenu、媒体键 GlobalShortcuts）gdbus 帮不上忙，那类功能要么另接 zbus，要么留空。

use std::process::Command;
use std::time::Duration;

/// 用的是哪条总线。桌面会话级的服务在 `Session`，BlueZ 这类系统服务在 `System`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bus {
    Session,
    System,
}

impl Bus {
    fn flag(self) -> &'static str {
        match self {
            Self::Session => "--session",
            Self::System => "--system",
        }
    }

    /// 由名字取总线，供调试用环境变量覆盖（如把假 org.bluez 挂在会话总线上）。
    pub fn named(name: &str) -> Option<Self> {
        match name.trim() {
            "session" => Some(Self::Session),
            "system" => Some(Self::System),
            _ => None,
        }
    }
}

/// 调 `gdbus call` 并把返回值解析成 `Value`；服务不在、方法不支持时返回 `None`。
pub fn call(bus: Bus, dest: &str, path: &str, method: &str, args: &[&str]) -> Option<Value> {
    let output = call_raw(bus, dest, path, method, args, None)?;
    parse(&output)
}

/// 调不会被阻塞住的方法（连接设备、扫描之类）时给个上限，免得占着轮询线程。
pub fn call_with_timeout(
    bus: Bus,
    dest: &str,
    path: &str,
    method: &str,
    args: &[&str],
    timeout: Duration,
) -> Option<Value> {
    let output = call_raw(bus, dest, path, method, args, Some(timeout))?;
    parse(&output)
}

/// 只在关心“成没成功”时用：返回原始文本，失败为 `None`。
pub fn call_raw(
    bus: Bus,
    dest: &str,
    path: &str,
    method: &str,
    args: &[&str],
    timeout: Option<Duration>,
) -> Option<String> {
    let mut command = Command::new("gdbus");
    command.args([
        "call",
        bus.flag(),
        "--dest",
        dest,
        "--object-path",
        path,
        "--method",
        method,
    ]);
    if let Some(timeout) = timeout {
        command.args(["--timeout", &timeout.as_secs().max(1).to_string()]);
    }
    let output = command
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

/// `org.freedesktop.DBus.Properties.GetAll`：一次把整个接口的属性取回来。
pub fn get_all(bus: Bus, dest: &str, path: &str, iface: &str) -> Option<Value> {
    call(
        bus,
        dest,
        path,
        "org.freedesktop.DBus.Properties.GetAll",
        &[iface],
    )
}

/// `Properties.Get`：只取一个属性（返回值被包在单元素元组里）。
pub fn get_property(bus: Bus, dest: &str, path: &str, iface: &str, name: &str) -> Option<Value> {
    let value = call(
        bus,
        dest,
        path,
        "org.freedesktop.DBus.Properties.Get",
        &[iface, name],
    )?;
    Some(first(&value).cloned().unwrap_or(value))
}

/// `Properties.Set`。`literal` 是带 GVariant 类型标注的字面量，如 `<0.8>`、`<true>`。
pub fn set_property(
    bus: Bus,
    dest: &str,
    path: &str,
    iface: &str,
    name: &str,
    literal: &str,
) -> bool {
    call(
        bus,
        dest,
        path,
        "org.freedesktop.DBus.Properties.Set",
        &[iface, name, literal],
    )
    .is_some()
}

/// 当前总线上的所有 well-known 名字。
pub fn list_names(bus: Bus) -> Vec<String> {
    let Some(value) = call(
        bus,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus.ListNames",
        &[],
    ) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    collect_strings(&value, &mut names);
    names
}

/// 按前缀筛服务名，例如 `org.mpris.MediaPlayer2.`。
pub fn names_with_prefix(bus: Bus, prefix: &str) -> Vec<String> {
    let mut names = list_names(bus);
    names.retain(|name| name.starts_with(prefix));
    names
}

// ---------------------------------------------------------------------------
// GVariant 文本 → Value
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Str(String),
    Num(f64),
    Bool(bool),
    List(Vec<Value>),
    Dict(Vec<(String, Value)>),
    Null,
}

impl Value {
    pub fn as_dict(&self) -> Option<&[(String, Value)]> {
        as_dict(self)
    }
}

/// 取出元组里的第一个值：gdbus 把方法返回值包成 `(返回值,)`。
pub fn first(value: &Value) -> Option<&Value> {
    match value {
        Value::List(items) => items.first(),
        other => Some(other),
    }
}

/// 找到返回值里的字典：`GetAll` 与 `ObjectManager.GetManagedObjects` 都被包在元组里。
pub fn as_dict(value: &Value) -> Option<&[(String, Value)]> {
    match value {
        Value::Dict(entries) => Some(entries.as_slice()),
        // gdbus 把方法返回值包在元组里：(<返回值>,)
        Value::List(items) => items.iter().find_map(|item| match item {
            Value::Dict(entries) => Some(entries.as_slice()),
            _ => None,
        }),
        _ => None,
    }
}

/// 取字段：先看本层，再向下一层子字典找（MPRIS 的曲目字段都在 `Metadata` 里）。
pub fn lookup<'a>(dict: &'a [(String, Value)], key: &str) -> Option<&'a Value> {
    if let Some(value) = dict
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
    {
        return Some(value);
    }
    dict.iter().find_map(|(_, value)| match value {
        Value::Dict(nested) => lookup(nested, key),
        _ => None,
    })
}

pub fn text(dict: &[(String, Value)], key: &str) -> Option<String> {
    match lookup(dict, key)? {
        Value::Str(text) => Some(text.clone()),
        // 字符串数组取第一个：xesam:artist 取主艺人命中率最高。
        Value::List(items) => items.iter().find_map(|item| match item {
            Value::Str(text) => Some(text.clone()),
            _ => None,
        }),
        _ => None,
    }
}

pub fn number(dict: &[(String, Value)], key: &str) -> Option<f64> {
    match lookup(dict, key)? {
        Value::Num(value) => Some(*value),
        Value::Str(text) => text.trim().parse().ok(),
        _ => None,
    }
}

pub fn flag(dict: &[(String, Value)], key: &str) -> Option<bool> {
    match lookup(dict, key)? {
        Value::Bool(value) => Some(*value),
        Value::Str(text) => match text.as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        Value::Num(value) => Some(*value != 0.0),
        _ => None,
    }
}

/// 从元组/字典里取出第一个数值（`Properties.Get` 的返回值总被包在元组里）。
pub fn first_number(value: &Value) -> Option<f64> {
    match value {
        Value::Num(number) => Some(*number),
        Value::List(items) => items.iter().find_map(first_number),
        Value::Dict(entries) => entries.iter().find_map(|(_, value)| first_number(value)),
        _ => None,
    }
}

pub fn collect_strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Str(text) => out.push(text.clone()),
        Value::List(items) => items.iter().for_each(|item| collect_strings(item, out)),
        Value::Dict(entries) => entries.iter().for_each(|(_, item)| collect_strings(item, out)),
        _ => {}
    }
}

/// GVariant 里表示类型的裸词，出现在值之前（如 `int64 123`、`byte 0x0b`）。
const TYPE_WORDS: &[&str] = &[
    "objectpath",
    "int8",
    "uint8",
    "int16",
    "uint16",
    "int32",
    "uint32",
    "int64",
    "uint64",
    "double",
    "boolean",
    "byte",
    "handle",
    "signature",
    "string",
    "variant",
    "nothing",
];

pub fn parse(text: &str) -> Option<Value> {
    let mut parser = Parser {
        text,
        src: text.as_bytes(),
        at: 0,
    };
    parser.space();
    let value = parser.value()?;
    parser.space();
    // 只接受恰好一个值：多余内容说明格式变了，按失败处理，免得把错误当成“读到了”。
    if parser.at < parser.src.len() {
        return None;
    }
    Some(value)
}

struct Parser<'a> {
    text: &'a str,
    src: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn space(&mut self) {
        while self.at < self.src.len() && self.src[self.at].is_ascii_whitespace() {
            self.at += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.at).copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        self.space();
        if self.peek() == Some(byte) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn value(&mut self) -> Option<Value> {
        self.space();
        match self.peek()? {
            b'<' => {
                self.at += 1;
                let inner = self.value().unwrap_or(Value::Null);
                self.eat(b'>');
                Some(inner)
            }
            b'[' => {
                self.at += 1;
                let mut items = Vec::new();
                loop {
                    self.space();
                    if self.peek().is_none() || self.eat(b']') {
                        break;
                    }
                    let start = self.at;
                    match self.value() {
                        Some(item) => items.push(item),
                        None => break,
                    }
                    self.eat(b',');
                    // 一个元素都没吃掉说明输入不认识，就地收手，别原地打转。
                    if self.at == start {
                        break;
                    }
                }
                Some(Value::List(items))
            }
            b'{' => {
                self.at += 1;
                let mut entries = Vec::new();
                loop {
                    self.space();
                    if self.peek().is_none() || self.eat(b'}') {
                        break;
                    }
                    let start = self.at;
                    // 键不一定是字符串：`a{oa{sa{sv}}}`（BlueZ 的 ObjectManager）用对象路径作键。
                    let key = match self.value()? {
                        Value::Str(text) => text,
                        Value::Num(number) => format_number(number),
                        Value::Bool(flag) => flag.to_string(),
                        _ => return None,
                    };
                    if !self.eat(b':') {
                        break;
                    }
                    let Some(item) = self.value() else { break };
                    entries.push((key, item));
                    self.eat(b',');
                    if self.at == start {
                        break;
                    }
                }
                Some(Value::Dict(entries))
            }
            b'(' => {
                self.at += 1;
                let mut items = Vec::new();
                loop {
                    self.space();
                    if self.peek().is_none() || self.eat(b')') {
                        break;
                    }
                    let start = self.at;
                    match self.value() {
                        Some(item) => items.push(item),
                        None => break,
                    }
                    self.eat(b',');
                    if self.at == start {
                        break;
                    }
                }
                Some(Value::List(items))
            }
            b'\'' => self.string().map(Value::Str),
            b'-' | b'+' | b'.' | b'0'..=b'9' => self.number().map(Value::Num),
            _ => {
                let word = self.word();
                match word.as_str() {
                    "true" => Some(Value::Bool(true)),
                    "false" => Some(Value::Bool(false)),
                    "nothing" => Some(Value::Null),
                    // 类型词、或 `@as` / `@a{sv}` 之类的注解，跳过继续读真正的值。
                    other if TYPE_WORDS.contains(&other) || other.starts_with('@') => {
                        self.value().or(Some(Value::Null))
                    }
                    // 未知词：可能是解析偏差，返回 Null 而不是中断整段。
                    _ => Some(Value::Null),
                }
            }
        }
    }

    fn string(&mut self) -> Option<String> {
        self.space();
        if self.peek() != Some(b'\'') {
            return None;
        }
        self.at += 1;
        let mut out = String::new();
        while let Some(byte) = self.peek() {
            self.at += 1;
            match byte {
                b'\'' => return Some(out),
                b'\\' => {
                    let escaped = self.peek()?;
                    self.at += 1;
                    match escaped {
                        b'n' => out.push('\n'),
                        b't' => out.push('\t'),
                        b'r' => out.push('\r'),
                        b'0' => out.push('\0'),
                        other => out.push(other as char),
                    }
                }
                // 多字节 UTF-8：从字符起点整体取一个字符，避免切开码点。
                _ => {
                    let start = self.at - 1;
                    let ch = self.text.get(start..)?.chars().next()?;
                    self.at = start + ch.len_utf8();
                    out.push(ch);
                }
            }
        }
        Some(out)
    }

    fn number(&mut self) -> Option<f64> {
        let start = self.at;
        // `byte 0x0b`：BlueZ 的数值属性大量用十六进制字节表示。
        if self.peek() == Some(b'0') && matches!(self.src.get(start + 1), Some(b'x' | b'X')) {
            self.at += 2;
            let digits = self.at;
            while self.peek().is_some_and(|byte| byte.is_ascii_hexdigit()) {
                self.at += 1;
            }
            return u64::from_str_radix(self.text.get(digits..self.at)?, 16)
                .ok()
                .map(|value| value as f64);
        }
        while let Some(byte) = self.peek() {
            if byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E') {
                self.at += 1;
            } else {
                break;
            }
        }
        self.text.get(start..self.at)?.parse().ok()
    }

    fn word(&mut self) -> String {
        let start = self.at;
        while let Some(byte) = self.peek() {
            if byte.is_ascii_alphanumeric()
                || matches!(byte, b'_' | b'-' | b'@' | b'{' | b'}' | b'(' | b')' | b'*')
            {
                self.at += 1;
            } else {
                break;
            }
        }
        self.text.get(start..self.at).unwrap_or_default().to_string()
    }
}

fn format_number(value: f64) -> String {
    if value.fract() == 0.0 && value.is_finite() && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实的 `gdbus call ... GetAll` 输出样式（网易云播放中）。
    const MPRIS_SAMPLE: &str = "({'PlaybackStatus': <'Playing'>, 'Metadata': <{'mpris:trackid': <objectpath '/org/mpris/MediaPlayer2/Track/12'>, 'mpris:length': <int64 215000000>, 'xesam:title': <'晴天'>, 'xesam:artist': <['周杰伦']>, 'xesam:album': <'叶惠美'>, 'mpris:artUrl': <'file:///tmp/cover.jpg'>}>, 'Position': <int64 42000000>, 'Volume': <0.85>, 'Rate': <1.0>},)";

    /// 真实 deepin 上 `org.bluez` 的 `GetManagedObjects` 片段：对象路径作键，含十六进制字节。
    const BLUEZ_SAMPLE: &str = "({objectpath '/org/bluez': {'org.freedesktop.DBus.Introspectable': @a{sv} {}, 'org.bluez.AgentManager1': {}}, \
        '/org/bluez/hci0': {'org.freedesktop.DBus.Introspectable': {}, 'org.bluez.Adapter1': {'Address': <'C4:3D:1A:08:2E:FA'>, 'Powered': <true>, 'Class': <uint32 8126732>, 'Version': <byte 0x0b>, 'UUIDs': <['0000110b-0000-1000-8000-00805f9b34fb', '0000180a-0000-1000-8000-00805f9b34fb']>}, \
        'org.bluez.GattManager1': {}}})";

    #[test]
    fn parses_typical_get_all_payload() {
        let value = parse(MPRIS_SAMPLE).expect("应能解析 GetAll 输出");
        let dict = as_dict(&value).expect("应拿到属性字典");
        assert_eq!(text(dict, "PlaybackStatus").as_deref(), Some("Playing"));
        assert_eq!(text(dict, "xesam:title").as_deref(), Some("晴天"));
        assert_eq!(text(dict, "xesam:artist").as_deref(), Some("周杰伦"));
        assert_eq!(number(dict, "mpris:length"), Some(215_000_000.0));
        assert_eq!(number(dict, "Volume"), Some(0.85));
        assert_eq!(
            text(dict, "mpris:trackid").as_deref(),
            Some("/org/mpris/MediaPlayer2/Track/12"),
            "objectpath 类型应还原成字符串"
        );
    }

    #[test]
    fn object_paths_work_as_dictionary_keys() {
        let value = parse(BLUEZ_SAMPLE).expect("应能解析 ObjectManager 输出");
        let objects = as_dict(&value).expect("应拿到对象表");
        assert_eq!(
            objects.iter().map(|(path, _)| path.as_str()).collect::<Vec<_>>(),
            vec!["/org/bluez", "/org/bluez/hci0"]
        );
        let adapter = objects
            .iter()
            .find(|(path, _)| path == "/org/bluez/hci0")
            .and_then(|(_, interfaces)| interfaces.as_dict())
            .and_then(|interfaces| lookup(interfaces, "org.bluez.Adapter1"))
            .and_then(Value::as_dict)
            .expect("适配器接口应有属性");
        assert_eq!(text(adapter, "Address").as_deref(), Some("C4:3D:1A:08:2E:FA"));
        assert_eq!(flag(adapter, "Powered"), Some(true));
        // `byte 0x0b` 必须按十六进制读成 11，否则后面的逗号会被吃掉、整段解析失败。
        assert_eq!(number(adapter, "Version"), Some(11.0));
        assert_eq!(number(adapter, "Class"), Some(8_126_732.0));
    }

    #[test]
    fn empty_typed_dicts_do_not_break_the_payload() {
        let value = parse("({objectpath '/x': {'a': @a{sv} {}, 'b': <uint8 7>}},)").unwrap();
        let dict = as_dict(&value).unwrap();
        assert_eq!(text(dict, "b"), None);
        assert_eq!(number(dict, "b"), Some(7.0));
    }

    #[test]
    fn escaped_quotes_and_unicode_are_preserved() {
        let value = parse("({'xesam:title': <'Don\\'t Stop \\u4e2d? 停'>},)").unwrap();
        let dict = as_dict(&value).unwrap();
        let title = text(dict, "xesam:title").unwrap();
        assert!(title.contains("Don't Stop"));
        assert!(title.contains('停'));
    }

    #[test]
    fn list_names_payload_yields_service_names() {
        let value = parse(
            "(['org.freedesktop.DBus', 'org.mpris.MediaPlayer2.kugou', 'org.mpris.MediaPlayer2.firefox.instance1234', ':1.42'],)",
        )
        .unwrap();
        let mut names = Vec::new();
        collect_strings(&value, &mut names);
        names.retain(|name| name.starts_with("org.mpris.MediaPlayer2."));
        assert_eq!(
            names,
            vec![
                "org.mpris.MediaPlayer2.kugou".to_string(),
                "org.mpris.MediaPlayer2.firefox.instance1234".to_string()
            ]
        );
    }

    #[test]
    fn garbage_input_is_rejected_instead_of_inventing_a_reading() {
        assert!(parse("GDBus.Error:org.freedesktop.DBus.Error.ServiceUnknown").is_none());
        assert!(parse("").is_none());
        assert!(parse("({'PlaybackStatus': <'Playing'>},) trailing").is_none());
    }

    #[test]
    fn properties_get_tuple_unwraps_to_the_bare_value() {
        let value = parse("(<0.85>,)").unwrap();
        assert_eq!(first_number(&value), Some(0.85));
        assert_eq!(first(&value), Some(&Value::Num(0.85)));
    }

    #[test]
    fn unknown_tokens_do_not_spin_forever() {
        // 曾经的坑：`uint8` 没进类型词表时解析器一个字符都不吃，容器循环会原地打转。
        let value = parse("({'b': <uint8 7>},)").expect("uint8 应按 8 位无符号整数解析");
        assert_eq!(number(as_dict(&value).unwrap(), "b"), Some(7.0));
        // 认不出的词只丢掉自己那段，不中断整段解析；这里能立刻返回，说明容器循环没在空转。
        let _ = parse("({'a': {@weird},})");
    }
}


