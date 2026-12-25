//! 原生电量协议的持久会话。设备句柄只在所属工作线程内使用。
use super::{BatteryProtocol, BatteryReading, BatterySource, ReadSlot, TargetUpdate};
use crate::bt::usb_hid::{self, TransferError};
use std::{
    collections::BTreeSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

static OWNERS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

pub(super) fn owns(id: &str) -> bool {
    OWNERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(id)
}

struct Owner(String);
impl Owner {
    fn acquire(id: &str) -> Option<Self> {
        OWNERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_owned())
            .then(|| Self(id.to_owned()))
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        OWNERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

pub(super) fn persistent(protocol: BatteryProtocol) -> bool {
    matches!(
        protocol,
        BatteryProtocol::HecateEx7Ultra | BatteryProtocol::WobRainy75V2
    )
}

trait Io {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn write(&mut self, bytes: &[u8], deadline: Instant) -> Result<(), TransferError>;
    fn read(&mut self, deadline: Instant) -> Result<Vec<u8>, TransferError>;
}
impl Io for usb_hid::Handle {
    fn write(&mut self, bytes: &[u8], deadline: Instant) -> Result<(), TransferError> {
        let result = self.write_status(bytes, deadline);
        #[cfg(test)]
        if std::env::var_os("DAOZAI_HID_TRACE").is_some() {
            eprintln!("HID write {:02x?}: {:?}", bytes, result);
        }
        result
    }
    fn read(&mut self, deadline: Instant) -> Result<Vec<u8>, TransferError> {
        let result = self.read_status(deadline);
        #[cfg(test)]
        if std::env::var_os("DAOZAI_HID_TRACE").is_some() {
            match &result {
                Ok(frame) => eprintln!(
                    "HID read len={} prefix={:02x?}",
                    frame.len(),
                    &frame[..frame.len().min(12)]
                ),
                Err(error) => eprintln!("HID read {:?}", error),
            }
        }
        result
    }
}

struct Session {
    io: Box<dyn Io>,
    protocol: BatteryProtocol,
    wired: bool,
}
impl Session {
    fn open(id: &str, protocol: BatteryProtocol) -> Option<Self> {
        let hardware = id.strip_prefix("usb:USB\\")?.split_once('\\')?.0;
        let (page, usage, input, output) = descriptor(protocol, hardware)?;
        Some(Self {
            io: Box::new(usb_hid::open_persistent(id, page, usage, input, output)?),
            protocol,
            wired: hardware == "VID_36B0&PID_3075",
        })
    }

    fn sample(&mut self, stop: &AtomicBool) -> Result<(u8, Option<bool>), TransferError> {
        if stop.load(Ordering::Acquire) {
            return Err(TransferError::Failed);
        }
        match self.protocol {
            BatteryProtocol::HecateEx7Ultra => {
                let deadline = self.io.now() + Duration::from_millis(1500);
                self.io.write(
                    &[0x04, 0, 0, 0x1a],
                    self.io.now() + Duration::from_millis(500),
                )?;
                self.reply(deadline, stop, parse_hecate)
            }
            BatteryProtocol::WobRainy75V2 => {
                if !self.wired {
                    self.io.write(
                        &[0, 0xbe, 0x93, 5, 1, 0xed],
                        self.io.now() + Duration::from_millis(500),
                    )?;
                    self.reply(self.io.now() + Duration::from_millis(1500), stop, wob_echo)?;
                }
                if stop.load(Ordering::Acquire) {
                    return Err(TransferError::Failed);
                }
                self.io.write(
                    &[0, 0xbe, 0xbb, 4, 0xed],
                    self.io.now() + Duration::from_millis(500),
                )?;
                self.reply(self.io.now() + Duration::from_secs(2), stop, parse_wob)
            }
            _ => Err(TransferError::Failed),
        }
    }

    fn reply<T>(
        &mut self,
        deadline: Instant,
        stop: &AtomicBool,
        parse: fn(&[u8]) -> Option<T>,
    ) -> Result<T, TransferError> {
        while self.io.now() < deadline && !stop.load(Ordering::Acquire) {
            let slice = deadline.min(self.io.now() + Duration::from_millis(100));
            match self.io.read(slice) {
                Ok(frame) => {
                    if let Some(reading) = parse(&frame) {
                        return Ok(reading);
                    }
                }
                Err(TransferError::Timeout) => {}
                Err(error) => return Err(error),
            }
        }
        Err(TransferError::Timeout)
    }
}

fn descriptor(protocol: BatteryProtocol, hardware: &str) -> Option<(u16, u16, usize, usize)> {
    match (protocol, hardware) {
        (BatteryProtocol::HecateEx7Ultra, "VID_35BB&PID_D00E") => Some((0xff1c, 0x92, 64, 64)),
        (BatteryProtocol::WobRainy75V2, "VID_36B0&PID_3071" | "VID_36B0&PID_3075") => {
            Some((0xff60, 0x61, 257, 257))
        }
        _ => None,
    }
}

fn parse_hecate(frame: &[u8]) -> Option<(u8, Option<bool>)> {
    (frame.len() >= 10 && frame.starts_with(&[4, 0, 0, 0x1a]) && frame[8] <= 100)
        .then(|| (frame[8], Some(frame[9] & 1 != 0)))
}

fn wob_frame(frame: &[u8]) -> &[u8] {
    if frame.starts_with(&[0, 0xbe]) {
        &frame[1..]
    } else {
        frame
    }
}

fn wob_echo(frame: &[u8]) -> Option<()> {
    wob_frame(frame)
        .starts_with(&[0xbe, 0x93, 5, 1, 0xed])
        .then_some(())
}

fn parse_wob(frame: &[u8]) -> Option<(u8, Option<bool>)> {
    let frame = wob_frame(frame);
    if frame.len() < 6 || !frame.starts_with(&[0xbe, 0xbb]) {
        return None;
    }
    // 实机无线固件还会返回 10 字节帧；电量和充电字段的位置相同。
    let length = match frame[2] {
        0 | 6 => 6,
        10 => 10,
        _ => return None,
    };
    (frame.len() >= length && frame[3] <= 100 && frame[length - 1] == 0xed)
        .then(|| (frame[3], Some(frame[4] != 0)))
}

fn source(protocol: BatteryProtocol, id: &str) -> BatterySource {
    if protocol == BatteryProtocol::WobRainy75V2 && id.starts_with("usb:USB\\VID_36B0&PID_3075\\") {
        BatterySource::UsbWired
    } else {
        BatterySource::UsbReceiver
    }
}

struct Query {
    reply: mpsc::Sender<TargetUpdate>,
    _slot: ReadSlot,
}

pub(super) struct Worker {
    requests: SyncSender<Query>,
    stop: Arc<AtomicBool>,
    id: String,
}
impl Worker {
    pub(super) fn start(id: &str, protocol: BatteryProtocol) -> Option<Self> {
        let instance = id.to_owned();
        Self::spawn(id, move || Session::open(&instance, protocol))
    }

    fn spawn(id: &str, mut open: impl FnMut() -> Option<Session> + Send + 'static) -> Option<Self> {
        let owner = Owner::acquire(id)?;
        let (tx, rx) = mpsc::sync_channel::<Query>(1);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        thread::Builder::new()
            .name("daozai-usb-session".into())
            .spawn(move || {
                let mut session = None;
                while !stopped.load(Ordering::Acquire) {
                    let query = match rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(query) => query,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    if stopped.load(Ordering::Acquire) {
                        break;
                    }
                    if session.is_none() {
                        session = open();
                    }
                    let source = session
                        .as_ref()
                        .map_or(BatterySource::UsbReceiver, |s| source(s.protocol, &owner.0));
                    let result = session.as_mut().map(|s| s.sample(&stopped));
                    let reading = match result {
                        Some(Ok((percent, charging))) => Some(BatteryReading::new(
                            percent,
                            source,
                            Instant::now(),
                            charging,
                        )),
                        Some(Err(TransferError::Timeout)) => None,
                        _ => {
                            session = None;
                            None
                        }
                    };
                    if !stopped.load(Ordering::Acquire) {
                        let _ = query.reply.send(TargetUpdate { reading, device_name: None });
                    }
                    drop(query);
                }
                // 所有 I/O 已结束且句柄已关闭，下一代会话才能占用同一物理实例。
                drop(session);
                drop(owner);
            })
            .ok()?;
        Some(Self {
            requests: tx,
            stop,
            id: id.to_owned(),
        })
    }

    pub(super) fn request(&self) -> Option<Receiver<TargetUpdate>> {
        let slot = ReadSlot::acquire(&self.id)?;
        let (reply, result) = mpsc::channel();
        self.requests.try_send(Query { reply, _slot: slot }).ok()?;
        Some(result)
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

#[cfg(test)]
#[path = "usb_battery_session_tests.rs"]
mod tests;
