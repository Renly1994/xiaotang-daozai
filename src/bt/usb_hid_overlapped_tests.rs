use super::*;
use crate::bt::usb_hid::Handle;
use std::{
    cell::UnsafeCell,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use windows::{
    core::{Owned, PCWSTR},
    Win32::{
        Foundation::{
            ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_DEVICE_NOT_CONNECTED, ERROR_IO_PENDING,
            ERROR_NOT_FOUND, ERROR_OPERATION_ABORTED, ERROR_PIPE_CONNECTED, GENERIC_READ,
            GENERIC_WRITE, WAIT_OBJECT_0,
        },
        Storage::FileSystem::{
            CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
            PIPE_ACCESS_DUPLEX,
        },
        System::{
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, PeekNamedPipe, PIPE_READMODE_BYTE,
                PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
            },
            Threading::{CreateEventW, WaitForSingleObject},
        },
    },
};

const DATA: &[u8; 8] = b"testdata";

fn event() -> Owned<HANDLE> {
    unsafe { Owned::new(CreateEventW(None, true, false, PCWSTR::null()).unwrap()) }
}

fn pipe() -> (Owned<HANDLE>, Vec<u16>) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let name: Vec<_> = format!(
        r"\\.\pipe\DaozaiOverlappedTest-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
    .encode_utf16()
    .chain([0])
    .collect();
    let file = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            4096,
            0,
            None,
        )
    };
    assert!(!file.is_invalid());
    (unsafe { Owned::new(file) }, name)
}

fn peer(name: &[u16]) -> Owned<HANDLE> {
    unsafe {
        Owned::new(
            CreateFileW(
                PCWSTR(name.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                Default::default(),
                None,
                OPEN_EXISTING,
                Default::default(),
                HANDLE::default(),
            )
            .unwrap(),
        )
    }
}

fn connected(file: HANDLE) {
    let operation = UnsafeCell::new(OVERLAPPED::default());
    let result = unsafe { ConnectNamedPipe(file, Some(operation.get())) };
    if result
        .as_ref()
        .is_err_and(|error| error.code() == HRESULT::from_win32(ERROR_IO_PENDING.0))
    {
        // 即使夹具建立失败，也先确认连接请求已退出，防止测试自身遗留栈指针。
        let _ = unsafe { CancelIoEx(file, Some(operation.get())) };
        let _ = unsafe { GetOverlappedResult(file, operation.get(), &mut 0, true) };
    }
    assert!(
        result.is_ok() || result.unwrap_err().code() == HRESULT::from_win32(ERROR_PIPE_CONNECTED.0)
    );
}

fn write(file: HANDLE) {
    let mut written = 0;
    unsafe {
        WriteFile(file, Some(DATA), Some(&mut written), None).unwrap();
    }
    assert_eq!(written, DATA.len() as u32);
}

struct Read {
    file: Owned<HANDLE>,
    _event: Owned<HANDLE>,
    operation: Box<UnsafeCell<OVERLAPPED>>,
    report: Box<UnsafeCell<[u8; 8]>>,
    started: bool,
}

impl Read {
    fn new(file: Owned<HANDLE>) -> Self {
        connected(*file);
        let event = event();
        let operation = Box::new(UnsafeCell::new(OVERLAPPED {
            hEvent: *event,
            ..Default::default()
        }));
        Self {
            file,
            _event: event,
            operation,
            report: Box::new(UnsafeCell::new([0; 8])),
            started: false,
        }
    }

    fn start(&mut self) -> bool {
        assert!(!self.started);
        let result = unsafe {
            ReadFile(
                *self.file,
                Some(&mut *self.report.get()),
                None,
                Some(self.operation.get()),
            )
        };
        let pending = result
            .as_ref()
            .is_err_and(|error| error.code() == HRESULT::from_win32(ERROR_IO_PENDING.0));
        self.started = result.is_ok() || pending;
        assert!(self.started);
        pending
    }

    fn complete(
        &self,
        api: &mut impl CompletionApi,
        deadline: Instant,
    ) -> std::result::Result<usize, TransferError> {
        complete_with(api, *self.file, &self.operation, deadline)
    }

    fn terminal(&self) {
        assert_ne!(
            unsafe { GetOverlappedResult(*self.file, self.operation.get(), &mut 0, false) }
                .err()
                .map(|error| error.code()),
            Some(HRESULT::from_win32(ERROR_IO_INCOMPLETE.0))
        );
    }

    fn data(&self) -> &[u8; 8] {
        self.terminal();
        // 确认终态后才借用内核此前写入的报告。
        unsafe { &*self.report.get() }
    }

    fn ready(&self) {
        assert_eq!(Win32.wait(*self.file, &self.operation, 3000).unwrap(), 8);
    }
}

impl Drop for Read {
    fn drop(&mut self) {
        if self.started {
            // 夹具独立保留操作和缓冲区，断言失败时也用真实 API 收尾。
            let _ = unsafe { CancelIoEx(*self.file, Some(self.operation.get())) };
            let _ = unsafe { GetOverlappedResult(*self.file, self.operation.get(), &mut 0, true) };
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Call {
    Wait(u32),
    WaitResult(std::result::Result<u32, HRESULT>),
    Cancel,
    CancelResult(std::result::Result<(), HRESULT>),
    Drain,
    DrainResult(std::result::Result<u32, HRESULT>),
}

#[derive(Default)]
struct Observed<'a> {
    calls: Vec<Call>,
    targets: Vec<(usize, usize)>,
    wait_error: Option<HRESULT>,
    wait_timeout: Option<u32>,
    cancel_error: Option<HRESULT>,
    before_wait: Option<Box<dyn FnMut() + 'a>>,
    before_cancel: Option<Box<dyn FnMut() + 'a>>,
    before_drain: Option<Box<dyn FnMut() + 'a>>,
}

impl Observed<'_> {
    fn target(&mut self, file: HANDLE, operation: &UnsafeCell<OVERLAPPED>) {
        self.targets
            .push((file.0 as usize, operation.get() as usize));
    }

    fn same_request(&self, read: &Read) {
        assert!(!self.targets.is_empty());
        assert!(self
            .targets
            .iter()
            .all(|target| *target == ((*read.file).0 as usize, read.operation.get() as usize)));
    }
}

impl CompletionApi for Observed<'_> {
    fn wait(
        &mut self,
        file: HANDLE,
        operation: &UnsafeCell<OVERLAPPED>,
        timeout: u32,
    ) -> Result<u32> {
        let timeout = self.wait_timeout.unwrap_or(timeout);
        self.target(file, operation);
        self.calls.push(Call::Wait(timeout));
        if let Some(before) = &mut self.before_wait {
            before();
        }
        let result = match self.wait_error {
            Some(code) => Err(code.into()),
            None => Win32.wait(file, operation, timeout),
        };
        self.calls.push(Call::WaitResult(
            result.as_ref().copied().map_err(|error| error.code()),
        ));
        result
    }

    fn cancel(&mut self, file: HANDLE, operation: &UnsafeCell<OVERLAPPED>) -> Result<()> {
        self.target(file, operation);
        self.calls.push(Call::Cancel);
        if let Some(before) = &mut self.before_cancel {
            before();
        }
        let result = match self.cancel_error {
            Some(code) => Err(code.into()),
            None => Win32.cancel(file, operation),
        };
        self.calls.push(Call::CancelResult(
            result.as_ref().copied().map_err(|error| error.code()),
        ));
        result
    }

    fn drain(&mut self, file: HANDLE, operation: &UnsafeCell<OVERLAPPED>) -> Result<u32> {
        self.target(file, operation);
        self.calls.push(Call::Drain);
        if let Some(before) = &mut self.before_drain {
            before();
        }
        let result = Win32.drain(file, operation);
        self.calls.push(Call::DrainResult(
            result.as_ref().copied().map_err(|error| error.code()),
        ));
        result
    }
}

#[test]
fn completed_read_returns_bytes_without_cancellation() {
    let (file, name) = pipe();
    let peer = peer(&name);
    let mut read = Read::new(file);
    write(*peer);
    read.start();
    read.ready();
    let mut api = Observed::default();
    assert_eq!(
        read.complete(&mut api, Instant::now() + Duration::from_secs(3)),
        Ok(8)
    );
    assert_eq!(read.data(), DATA);
    assert!(matches!(
        &api.calls[..],
        [Call::Wait(_), Call::WaitResult(Ok(8))]
    ));
    api.same_request(&read);
    read.terminal();
}

#[test]
fn pending_read_completes_from_another_thread() {
    let (file, name) = pipe();
    let (ready, established) = mpsc::channel();
    let (go, receive) = mpsc::channel();
    let worker = thread::spawn(move || {
        let peer = peer(&name);
        ready.send(()).unwrap();
        receive.recv_timeout(Duration::from_secs(3)).unwrap();
        write(*peer);
    });
    established.recv_timeout(Duration::from_secs(3)).unwrap();
    let mut read = Read::new(file);
    assert!(read.start());
    let mut api = Observed {
        before_wait: Some(Box::new(|| go.send(()).unwrap())),
        ..Default::default()
    };
    let result = read.complete(&mut api, Instant::now() + Duration::from_secs(3));
    worker.join().unwrap();
    assert_eq!(result, Ok(8));
    assert_eq!(read.data(), DATA);
    assert!(matches!(
        &api.calls[..],
        [Call::Wait(_), Call::WaitResult(Ok(8))]
    ));
    api.same_request(&read);
    read.terminal();
}

#[test]
fn real_timeout_cancels_then_waits_for_aborted_completion() {
    let (file, name) = pipe();
    let _peer = peer(&name);
    let mut read = Read::new(file);
    assert!(read.start());
    let mut api = Observed {
        wait_timeout: Some(1),
        ..Default::default()
    };
    assert_eq!(
        read.complete(&mut api, Instant::now() + Duration::from_millis(20)),
        Err(TransferError::Timeout)
    );
    assert!(
        matches!(&api.calls[..], [Call::Wait(1), Call::WaitResult(Err(code)), Call::Cancel,
        Call::CancelResult(Ok(())), Call::Drain, Call::DrainResult(Err(aborted))]
        if *code == HRESULT::from_win32(WAIT_TIMEOUT.0) && *aborted == HRESULT::from_win32(ERROR_OPERATION_ABORTED.0))
    );
    api.same_request(&read);
    read.terminal();
}

#[test]
fn zero_wait_incomplete_is_a_timeout_and_is_drained() {
    let (file, name) = pipe();
    let _peer = peer(&name);
    let mut read = Read::new(file);
    assert!(read.start());
    let mut api = Observed::default();
    assert_eq!(
        read.complete(&mut api, Instant::now()),
        Err(TransferError::Timeout)
    );
    assert_eq!(api.calls[0], Call::Wait(0));
    assert_eq!(
        api.calls[1],
        Call::WaitResult(Err(HRESULT::from_win32(ERROR_IO_INCOMPLETE.0)))
    );
    assert_eq!(api.calls[4], Call::Drain);
    api.same_request(&read);
    read.terminal();
}

#[test]
fn completed_but_late_read_stays_a_timeout_without_cancel() {
    let (file, name) = pipe();
    let peer = peer(&name);
    let mut read = Read::new(file);
    write(*peer);
    read.start();
    read.ready();
    let mut api = Observed::default();
    assert_eq!(
        read.complete(&mut api, Instant::now() - Duration::from_millis(1)),
        Err(TransferError::Timeout)
    );
    assert_eq!(api.calls, [Call::Wait(0), Call::WaitResult(Ok(8))]);
    read.terminal();
}

#[test]
fn completion_before_cancel_not_found_still_drains_and_keeps_timeout() {
    let (file, name) = pipe();
    let peer = peer(&name);
    let mut read = Read::new(file);
    assert!(read.start());
    let event = *read._event;
    let mut api = Observed {
        before_cancel: Some(Box::new(|| {
            write(*peer);
            assert_eq!(unsafe { WaitForSingleObject(event, 3000) }, WAIT_OBJECT_0);
        })),
        ..Default::default()
    };
    assert_eq!(
        read.complete(&mut api, Instant::now()),
        Err(TransferError::Timeout)
    );
    assert!(
        matches!(&api.calls[2..], [Call::Cancel, Call::CancelResult(Err(code)), Call::Drain, Call::DrainResult(Ok(8))]
        if *code == HRESULT::from_win32(ERROR_NOT_FOUND.0))
    );
    assert_eq!(read.data(), DATA);
    api.same_request(&read);
    read.terminal();
}

#[test]
fn injected_wait_failure_cancels_and_drains_real_pending_io() {
    let (file, name) = pipe();
    let _peer = peer(&name);
    let mut read = Read::new(file);
    assert!(read.start());
    let mut api = Observed {
        wait_error: Some(HRESULT::from_win32(ERROR_DEVICE_NOT_CONNECTED.0)),
        ..Default::default()
    };
    assert_eq!(
        read.complete(&mut api, Instant::now() + Duration::from_secs(3)),
        Err(TransferError::Failed)
    );
    assert!(
        matches!(&api.calls[2..], [Call::Cancel, Call::CancelResult(Ok(())), Call::Drain,
        Call::DrainResult(Err(code))] if *code == HRESULT::from_win32(ERROR_OPERATION_ABORTED.0))
    );
    api.same_request(&read);
    read.terminal();
}

#[test]
fn peer_disconnect_drains_error_completion_without_returning_timeout() {
    let (file, name) = pipe();
    let peer = peer(&name);
    let mut read = Read::new(file);
    assert!(read.start());
    drop(peer);
    let mut api = Observed::default();
    assert_eq!(
        read.complete(&mut api, Instant::now() + Duration::from_secs(3)),
        Err(TransferError::Failed)
    );
    assert_eq!(
        api.calls.last(),
        Some(&Call::DrainResult(Err(HRESULT::from_win32(
            ERROR_BROKEN_PIPE.0
        ))))
    );
    api.same_request(&read);
    read.terminal();
}

#[test]
fn cancel_failure_still_blocks_until_real_completion_before_return() {
    let (file, name) = pipe();
    let (ready, established) = mpsc::channel();
    let (go, receive) = mpsc::channel();
    let (returned, completion) = mpsc::channel();
    let worker = thread::spawn(move || {
        let peer = peer(&name);
        ready.send(()).unwrap();
        receive.recv_timeout(Duration::from_secs(3)).unwrap();
        let blocked = matches!(
            completion.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        write(*peer);
        blocked
    });
    established.recv_timeout(Duration::from_secs(3)).unwrap();
    let mut read = Read::new(file);
    assert!(read.start());
    let mut api = Observed {
        wait_error: Some(HRESULT::from_win32(WAIT_TIMEOUT.0)),
        cancel_error: Some(HRESULT::from_win32(ERROR_ACCESS_DENIED.0)),
        before_drain: Some(Box::new(|| go.send(()).unwrap())),
        ..Default::default()
    };
    let result = read.complete(&mut api, Instant::now() + Duration::from_secs(3));
    let _ = returned.send(());
    let blocked = worker.join().unwrap();
    assert_eq!(result, Err(TransferError::Timeout));
    assert!(blocked, "完成等待返回早于内核 I/O 完成");
    assert!(
        matches!(&api.calls[2..], [Call::Cancel, Call::CancelResult(Err(code)), Call::Drain, Call::DrainResult(Ok(8))]
        if *code == HRESULT::from_win32(ERROR_ACCESS_DENIED.0))
    );
    assert_eq!(read.data(), DATA);
    api.same_request(&read);
    read.terminal();
}

#[test]
fn handle_timeout_can_reuse_event_and_buffer_for_next_read_and_write() {
    let (file, name) = pipe();
    let peer = peer(&name);
    connected(*file);
    let mut handle = Handle {
        file,
        event: event(),
        input_len: 8,
        output_len: 8,
        feature_len: 0,
    };
    assert_eq!(
        handle.read_status(Instant::now() + Duration::from_millis(20)),
        Err(TransferError::Timeout)
    );
    write(*peer);
    assert_eq!(
        handle
            .read_status(Instant::now() + Duration::from_secs(3))
            .unwrap(),
        DATA
    );
    assert!(handle
        .write_status(DATA, Instant::now() + Duration::from_secs(3))
        .is_ok());
    let mut available = 0;
    unsafe {
        PeekNamedPipe(*peer, None, 0, None, Some(&mut available), None).unwrap();
    }
    assert_eq!(available, 8);
    let mut received = [0; 8];
    let mut bytes = 0;
    unsafe {
        ReadFile(*peer, Some(&mut received), Some(&mut bytes), None).unwrap();
    }
    assert_eq!(bytes, 8);
    assert_eq!(&received, DATA);
}
