//! HID 报告提交后的 Win32 完成与取消；缓冲区及 OVERLAPPED 由调用方持有。
use super::TransferError;
use std::{cell::UnsafeCell, time::Instant};
use windows::{
    core::{Result, HRESULT},
    Win32::{
        Foundation::{ERROR_IO_INCOMPLETE, HANDLE, WAIT_TIMEOUT},
        System::IO::{CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED},
    },
};

// 内核可在等待期间写入操作结构；共享借用只指向 UnsafeCell。
// 在 Win32 调用边界注入故障，测试仍使用真实 pending I/O 及内核完成通知。
trait CompletionApi {
    fn wait(
        &mut self,
        file: HANDLE,
        operation: &UnsafeCell<OVERLAPPED>,
        timeout: u32,
    ) -> Result<u32>;
    fn cancel(&mut self, file: HANDLE, operation: &UnsafeCell<OVERLAPPED>) -> Result<()>;
    fn drain(&mut self, file: HANDLE, operation: &UnsafeCell<OVERLAPPED>) -> Result<u32>;
}

struct Win32;

impl CompletionApi for Win32 {
    fn wait(
        &mut self,
        file: HANDLE,
        operation: &UnsafeCell<OVERLAPPED>,
        timeout: u32,
    ) -> Result<u32> {
        let mut bytes = 0;
        unsafe {
            GetOverlappedResultEx(file, operation.get(), &mut bytes, timeout, false)?;
        }
        Ok(bytes)
    }

    fn cancel(&mut self, file: HANDLE, operation: &UnsafeCell<OVERLAPPED>) -> Result<()> {
        unsafe { CancelIoEx(file, Some(operation.get())) }
    }

    fn drain(&mut self, file: HANDLE, operation: &UnsafeCell<OVERLAPPED>) -> Result<u32> {
        let mut bytes = 0;
        unsafe {
            GetOverlappedResult(file, operation.get(), &mut bytes, true)?;
        }
        Ok(bytes)
    }
}

pub(super) fn complete(
    file: HANDLE,
    operation: &UnsafeCell<OVERLAPPED>,
    deadline: Instant,
) -> std::result::Result<usize, TransferError> {
    complete_with(&mut Win32, file, operation, deadline)
}

fn complete_with(
    api: &mut impl CompletionApi,
    file: HANDLE,
    operation: &UnsafeCell<OVERLAPPED>,
    deadline: Instant,
) -> std::result::Result<usize, TransferError> {
    let timeout = deadline
        .saturating_duration_since(Instant::now())
        .as_millis()
        .min(u128::from(u32::MAX - 1)) as u32;
    let error = match api.wait(file, operation, timeout) {
        Ok(bytes) => {
            return (Instant::now() <= deadline)
                .then_some(bytes as usize)
                .ok_or(TransferError::Timeout)
        }
        Err(error) => error.code(),
    };
    // 零毫秒查询未完成时返回 IO_INCOMPLETE，同样属于等待预算耗尽。
    let timed_out = [WAIT_TIMEOUT.0, ERROR_IO_INCOMPLETE.0]
        .into_iter()
        .any(|code| error == HRESULT::from_win32(code));
    // 取消失败或与完成竞态时，也必须等 I/O 退出再释放操作结构及缓冲区。
    let _ = api.cancel(file, operation);
    let _ = api.drain(file, operation);
    Err(if timed_out {
        TransferError::Timeout
    } else {
        TransferError::Failed
    })
}

#[cfg(test)]
#[path = "usb_hid_overlapped_tests.rs"]
mod tests;
