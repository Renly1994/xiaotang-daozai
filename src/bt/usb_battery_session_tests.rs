use super::*;
use std::{collections::VecDeque, sync::atomic::AtomicUsize};

fn frame(level: u8, charging: u8) -> Vec<u8> {
    let mut bytes = vec![0; 64];
    bytes[..4].copy_from_slice(&[4, 0, 0, 0x1a]);
    bytes[8] = level;
    bytes[9] = charging;
    bytes
}

type Replies = Arc<Mutex<VecDeque<Result<Vec<u8>, TransferError>>>>;
struct Fake {
    clock: Instant,
    replies: Replies,
    writes: Arc<Mutex<Vec<Vec<u8>>>>,
    closed: Arc<AtomicUsize>,
    gate: Option<(mpsc::Sender<()>, Receiver<()>)>,
}
impl Fake {
    fn new(replies: Replies, closed: Arc<AtomicUsize>) -> Self {
        Self {
            clock: Instant::now(),
            replies,
            writes: Default::default(),
            closed,
            gate: None,
        }
    }
}
impl Io for Fake {
    fn now(&self) -> Instant {
        self.clock
    }
    fn write(&mut self, bytes: &[u8], _: Instant) -> Result<(), TransferError> {
        self.writes.lock().unwrap().push(bytes.to_vec());
        Ok(())
    }
    fn read(&mut self, deadline: Instant) -> Result<Vec<u8>, TransferError> {
        if let Some((started, proceed)) = self.gate.take() {
            started.send(()).unwrap();
            proceed.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        let result = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Err(TransferError::Timeout));
        if result == Err(TransferError::Timeout) {
            self.clock = deadline;
        }
        result
    }
}
impl Drop for Fake {
    fn drop(&mut self) {
        self.closed.fetch_add(1, Ordering::SeqCst);
    }
}

fn replies(values: impl IntoIterator<Item = Result<Vec<u8>, TransferError>>) -> Replies {
    Arc::new(Mutex::new(values.into_iter().collect()))
}
fn id() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!(
        "usb-session-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )
}
fn released(id: &str) {
    let until = Instant::now() + Duration::from_secs(3);
    while owns(id) && Instant::now() < until {
        thread::sleep(Duration::from_millis(1));
    }
    assert!(
        !owns(id),
        "session must release the device after I/O and close"
    );
}
fn sample(worker: &Worker) -> Option<BatteryReading> {
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(result) = worker.request() {
            return result.recv_timeout(Duration::from_secs(5)).unwrap().reading;
        }
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn hecate_identity_and_frames_are_narrow() {
    assert_eq!(
        descriptor(BatteryProtocol::HecateEx7Ultra, "VID_35BB&PID_D00E"),
        Some((0xff1c, 0x92, 64, 64))
    );
    assert_eq!(
        descriptor(BatteryProtocol::HecateEx7Ultra, "VID_35BB&PID_D00F"),
        None
    );
    assert_eq!(
        descriptor(BatteryProtocol::CompX, "VID_35BB&PID_D00E"),
        None
    );
    assert!(Session::open(
        r"usb:USB\VID_35BB&PID_D00F\OTHER",
        BatteryProtocol::HecateEx7Ultra
    )
    .is_none());
    assert!(Session::open("invalid", BatteryProtocol::HecateEx7Ultra).is_none());
    for percent in [0, 1, 99, 100] {
        assert_eq!(
            parse_hecate(&frame(percent, 0)),
            Some((percent, Some(false)))
        );
        assert_eq!(
            parse_hecate(&frame(percent, 1)),
            Some((percent, Some(true)))
        );
    }
    for offset in [0, 1, 2, 3] {
        let mut bad = frame(50, 0);
        bad[offset] ^= 1;
        assert_eq!(parse_hecate(&bad), None);
    }
    assert_eq!(parse_hecate(&frame(101, 0)), None);
    for len in 0..10 {
        assert_eq!(parse_hecate(&frame(50, 0)[..len]), None);
    }
}

#[test]
fn hecate_query_ignores_noise_and_uses_existing_command() {
    let closed = Arc::new(AtomicUsize::new(0));
    let fake = Fake::new(replies([Ok(vec![0; 64]), Ok(frame(50, 1))]), closed.clone());
    let writes = fake.writes.clone();
    let mut session = Session {
        io: Box::new(fake),
        protocol: BatteryProtocol::HecateEx7Ultra,
        wired: false,
    };
    assert_eq!(
        session.sample(&AtomicBool::new(false)),
        Ok((50, Some(true)))
    );
    assert_eq!(*writes.lock().unwrap(), [vec![4, 0, 0, 0x1a]]);
    drop(session);
    assert_eq!(closed.load(Ordering::SeqCst), 1);
}

#[test]
fn session_reuses_handle_after_success_and_timeout_but_reopens_on_io_failure() {
    let key = id();
    let opened = Arc::new(AtomicUsize::new(0));
    let closed = Arc::new(AtomicUsize::new(0));
    let input = replies([Ok(frame(42, 0))]);
    let (count, drops, queue) = (opened.clone(), closed.clone(), input.clone());
    let worker = Worker::spawn(&key, move || {
        count.fetch_add(1, Ordering::SeqCst);
        Some(Session {
            io: Box::new(Fake::new(queue.clone(), drops.clone())),
            protocol: BatteryProtocol::HecateEx7Ultra,
            wired: false,
        })
    })
    .unwrap();
    assert_eq!(sample(&worker).unwrap().percent, 42);
    assert!(sample(&worker).is_none());
    input.lock().unwrap().push_back(Ok(frame(43, 1)));
    assert_eq!(sample(&worker).unwrap().percent, 43);
    assert_eq!(opened.load(Ordering::SeqCst), 1);
    assert_eq!(closed.load(Ordering::SeqCst), 0);
    input.lock().unwrap().push_back(Err(TransferError::Failed));
    assert!(sample(&worker).is_none());
    assert_eq!(closed.load(Ordering::SeqCst), 1);
    input.lock().unwrap().push_back(Ok(frame(44, 0)));
    assert_eq!(sample(&worker).unwrap().percent, 44);
    assert_eq!(opened.load(Ordering::SeqCst), 2);
    drop(worker);
    released(&key);
    assert_eq!(closed.load(Ordering::SeqCst), 2);
}

#[test]
fn shutdown_coalesces_queries_and_rejects_late_results_before_reopening() {
    let key = id();
    let closed = Arc::new(AtomicUsize::new(0));
    let (started, ready) = mpsc::channel();
    let (proceed, gate) = mpsc::channel();
    let mut gate = Some((started, gate));
    let drops = closed.clone();
    let worker = Worker::spawn(&key, move || {
        let mut fake = Fake::new(replies([Ok(frame(17, 0))]), drops.clone());
        fake.gate = gate.take();
        Some(Session {
            io: Box::new(fake),
            protocol: BatteryProtocol::HecateEx7Ultra,
            wired: false,
        })
    })
    .unwrap();
    let result = worker.request().unwrap();
    ready.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(worker.request().is_none());
    assert!(super::super::is_reading(&key));
    drop(worker);
    assert!(
        Worker::spawn(&key, || None).is_none(),
        "retiring session retains ownership"
    );
    assert_eq!(closed.load(Ordering::SeqCst), 0);
    proceed.send(()).unwrap();
    assert!(
        result.recv_timeout(Duration::from_secs(3)).is_err(),
        "retired result is discarded"
    );
    released(&key);
    assert_eq!(closed.load(Ordering::SeqCst), 1);
    let replacement = Worker::spawn(&key, || {
        Some(Session {
            io: Box::new(Fake::new(replies([Ok(frame(99, 1))]), Default::default())),
            protocol: BatteryProtocol::HecateEx7Ultra,
            wired: false,
        })
    })
    .unwrap();
    assert_eq!(sample(&replacement).unwrap().percent, 99);
    drop(replacement);
    released(&key);
}

#[test]
fn identical_devices_have_separate_sessions() {
    let keys = [id(), id()];
    let workers: Vec<_> = keys
        .iter()
        .zip([12, 88])
        .map(|(key, percent)| {
            Worker::spawn(key, move || {
                Some(Session {
                    io: Box::new(Fake::new(
                        replies([Ok(frame(percent, 0))]),
                        Default::default(),
                    )),
                    protocol: BatteryProtocol::HecateEx7Ultra,
                    wired: false,
                })
            })
            .unwrap()
        })
        .collect();
    let requests: Vec<_> = workers.iter().map(|w| w.request().unwrap()).collect();
    for (rx, percent) in requests.into_iter().zip([12, 88]) {
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(3))
                .unwrap()
                .reading
                .unwrap()
                .percent,
            percent
        );
    }
    drop(workers);
    for key in keys {
        released(&key);
    }
}

#[test]
fn poller_uses_existing_success_retry_and_freshness_rules() {
    use super::super::{Device, Poller, Target, POLL_INTERVAL, RETRY_INTERVAL};
    let now = Instant::now();
    let mut target = Target::new(BatteryProtocol::HecateEx7Ultra, now);
    for success in [true, false] {
        let (tx, rx) = mpsc::channel();
        target.task = Some(rx);
        tx.send(super::super::TargetUpdate {
            reading: success.then(|| BatteryReading::new(42, BatterySource::UsbReceiver, now, Some(false))),
            device_name: None,
        })
        .unwrap();
        target.collect(now);
        assert_eq!(
            target.next_read,
            now + if success {
                POLL_INTERVAL
            } else {
                RETRY_INTERVAL
            }
        );
        assert_eq!(target.reading.is_some(), success);
    }
    let device = Device {
        id: r"usb:USB\VID_35BB&PID_D00E\FIXTURE".into(),
        ..Default::default()
    };
    for enhancement in [false, true] {
        let mut poller = Poller::new();
        poller.sync(std::slice::from_ref(&device), None, now, enhancement);
        assert_eq!(
            poller.target_ids().collect::<Vec<_>>(),
            [device.id.as_str()]
        );
        assert_eq!(
            poller.targets[&device.id].protocol,
            BatteryProtocol::HecateEx7Ultra
        );
    }
}

#[test]
#[ignore = "需要连接指定设备，并设置 DAOZAI_HID_INSTANCE；请先退出其他电量采集程序"]
fn hecate_hardware_keeps_one_session_for_repeated_reads() {
    let key = format!(
        "usb:{}",
        std::env::var("DAOZAI_HID_INSTANCE").expect("set physical USB instance")
    );
    let worker = Worker::start(&key, BatteryProtocol::HecateEx7Ultra).expect("session worker");
    for _ in 0..3 {
        let reading = sample(&worker).expect("HECATE must return a valid battery report");
        assert!(reading.percent <= 100);
        assert!(reading.charging.is_some());
        println!(
            "HECATE: {}%, charging={:?}",
            reading.percent, reading.charging
        );
    }
    drop(worker);
    released(&key);
}

#[test]
fn wob_matches_only_documented_devices_and_frames() {
    for hardware in ["VID_36B0&PID_3071", "VID_36B0&PID_3075"] {
        assert_eq!(
            descriptor(BatteryProtocol::WobRainy75V2, hardware),
            Some((0xff60, 0x61, 257, 257))
        );
    }
    for hardware in [
        "VID_36B0&PID_3079",
        "VID_36B0&PID_3070",
        "VID_35BB&PID_3071",
    ] {
        assert_eq!(descriptor(BatteryProtocol::WobRainy75V2, hardware), None);
    }
    for percent in [0, 1, 99, 100] {
        for length in [0, 6, 10] {
            for charging in [0, 1, 2] {
                let mut frame = vec![0; if length == 10 { 10 } else { 6 }];
                frame[..5].copy_from_slice(&[0xbe, 0xbb, length, percent, charging]);
                *frame.last_mut().unwrap() = 0xed;
                assert_eq!(parse_wob(&frame), Some((percent, Some(charging != 0))));
                let mut padded = vec![0];
                padded.extend(frame);
                padded.resize(257, 0);
                assert_eq!(parse_wob(&padded), Some((percent, Some(charging != 0))));
            }
        }
    }
    for frame in [
        vec![],
        vec![0xbe, 0xbb, 6],
        vec![0xbe, 0x93, 5, 1, 0xed],
        vec![0xbe, 0xbb, 6, 101, 0, 0xed],
        vec![0xbe, 0xbb, 6, 50, 0, 0],
        vec![0xbe, 0xbb, 5, 50, 0xed, 0],
        vec![0xbe, 0xbb, 255, 50, 0, 0xed],
    ] {
        assert_eq!(parse_wob(&frame), None);
    }
}

#[test]
fn wob_requires_handshake_before_query_and_keeps_session_after_timeout() {
    let input = replies([]);
    let fake = Fake::new(input.clone(), Default::default());
    let writes = fake.writes.clone();
    let mut session = Session {
        io: Box::new(fake),
        protocol: BatteryProtocol::WobRainy75V2,
        wired: false,
    };
    let stop = AtomicBool::new(false);
    assert_eq!(session.sample(&stop), Err(TransferError::Timeout));
    assert_eq!(*writes.lock().unwrap(), [vec![0, 0xbe, 0x93, 5, 1, 0xed]]);
    input.lock().unwrap().extend([
        Ok(vec![0xbe, 0xbb, 6, 20, 0, 0xed]), // stale battery is not a handshake
        Ok(vec![0, 0xbe, 0x93, 5, 1, 0xed]),
        Ok(vec![0xbe, 0x93, 5, 1, 0xed]), // echoed handshake is not battery
        Ok(vec![0, 0xbe, 0xbb, 6, 42, 1, 0xed]),
    ]);
    assert_eq!(session.sample(&stop), Ok((42, Some(true))));
    assert_eq!(
        *writes.lock().unwrap(),
        [
            vec![0, 0xbe, 0x93, 5, 1, 0xed],
            vec![0, 0xbe, 0x93, 5, 1, 0xed],
            vec![0, 0xbe, 0xbb, 4, 0xed]
        ]
    );
}

#[test]
fn wob_wired_is_native_keyboard_and_not_an_enhanced_receiver() {
    use super::super::{Device, DeviceKind, Poller};
    use crate::bt::compat::builtin_receivers;
    assert!(builtin_receivers()
        .receiver_name("VID_36B0&PID_3075")
        .is_none());
    let now = Instant::now();
    for enhancement in [false, true] {
        let mut devices: Vec<_> = ["3071", "3075"]
            .into_iter()
            .map(|pid| Device {
                id: format!(r"usb:USB\VID_36B0&PID_{pid}\FIXTURE"),
                ..Default::default()
            })
            .collect();
        let mut poller = Poller::new();
        poller.sync(&devices, None, now, enhancement);
        assert_eq!(poller.target_ids().count(), 2);
        poller.poll(&mut devices, now, |_| true);
        for device in devices {
            assert_eq!(
                poller.targets[&device.id].protocol,
                BatteryProtocol::WobRainy75V2
            );
            assert_eq!(device.icon_kind(), DeviceKind::Other); // discovery sets connection type
        }
    }
    assert_eq!(
        source(
            BatteryProtocol::WobRainy75V2,
            r"usb:USB\VID_36B0&PID_3075\X"
        ),
        BatterySource::UsbWired
    );
    assert_eq!(
        source(
            BatteryProtocol::WobRainy75V2,
            r"usb:USB\VID_36B0&PID_3071\X"
        ),
        BatterySource::UsbReceiver
    );
    assert_ne!(
        BatterySource::UsbWired.label(),
        BatterySource::UsbReceiver.label()
    );
}

#[test]
#[ignore = "需要连接雨75 V2，并设置 DAOZAI_HID_INSTANCE；请先退出其他电量采集程序"]
fn wob_hardware_repeats_handshake_and_battery_query() {
    let key = format!(
        "usb:{}",
        std::env::var("DAOZAI_HID_INSTANCE").expect("set physical USB instance")
    );
    let worker = Worker::start(&key, BatteryProtocol::WobRainy75V2).expect("session worker");
    for _ in 0..3 {
        let reading = sample(&worker).expect("WOB must return a valid battery report");
        assert!(reading.percent <= 100);
        assert!(reading.charging.is_some());
        assert_eq!(reading.source, source(BatteryProtocol::WobRainy75V2, &key));
        println!(
            "WOB: {}%, charging={:?}, source={:?}",
            reading.percent, reading.charging, reading.source
        );
    }
    drop(worker);
    released(&key);
}

#[test]
#[ignore = "需要同时连接两款设备，设置 DAOZAI_HECATE_INSTANCE 和 DAOZAI_WOB_INSTANCE，并退出其他采集程序"]
fn both_hardware_devices_use_native_poller_without_shared_readings() {
    use super::super::{Device, Poller};
    let mut devices: Vec<_> = ["DAOZAI_HECATE_INSTANCE", "DAOZAI_WOB_INSTANCE"]
        .into_iter()
        .map(|name| Device {
            id: format!(
                "usb:{}",
                std::env::var(name).expect("set physical instance")
            ),
            ..Default::default()
        })
        .collect();
    let ids: Vec<_> = devices.iter().map(|d| d.id.clone()).collect();
    let mut poller = Poller::new();
    for enhancement in [false, true] {
        poller.sync(&devices, None, Instant::now(), enhancement);
        assert_eq!(poller.target_ids().count(), 2);
        for _ in 0..3 {
            let start = Instant::now();
            for target in poller.targets.values_mut() {
                target.next_read = start;
            }
            loop {
                poller.poll(&mut devices, Instant::now(), |_| false);
                if devices
                    .iter()
                    .all(|d| d.reading.as_ref().is_some_and(|r| r.observed >= start))
                {
                    break;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(6),
                    "both devices must supply fresh reports"
                );
                thread::sleep(Duration::from_millis(10));
            }
            assert!(devices.iter().all(|d| d.battery.is_some()));
            println!("native poller: both devices fresh; enhancement={enhancement}");
        }
    }
    drop(poller);
    for key in ids {
        released(&key);
    }
}

#[test]
fn wob_wired_queries_battery_without_entering_wireless_session() {
    let fake = Fake::new(
        replies([Ok(vec![0, 0xbe, 0xbb, 6, 50, 2, 0xed])]),
        Default::default(),
    );
    let writes = fake.writes.clone();
    let mut session = Session {
        io: Box::new(fake),
        protocol: BatteryProtocol::WobRainy75V2,
        wired: true,
    };
    assert_eq!(
        session.sample(&AtomicBool::new(false)),
        Ok((50, Some(true)))
    );
    assert_eq!(*writes.lock().unwrap(), [vec![0, 0xbe, 0xbb, 4, 0xed]]);
}
