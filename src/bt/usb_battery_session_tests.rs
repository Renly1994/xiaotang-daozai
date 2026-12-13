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
            return result.recv_timeout(Duration::from_secs(3)).unwrap().reading;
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
