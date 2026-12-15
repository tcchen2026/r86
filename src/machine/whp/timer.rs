//! A one-shot timer wakes a blocking WHvRunVirtualProcessor. Only the
//! core thread touches the virtual devices and chooses the next deadline.
use super::api::{Cancel, PartitionHandle};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicI32, Ordering::SeqCst},
};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::*;
use windows::core::PCWSTR;

#[derive(Default)]
struct Wake {
    running: AtomicBool,
    fired: AtomicBool,
    error: AtomicI32,
}

pub(super) struct Timer {
    timer: OwnedHandle,
    stop: OwnedHandle,
    worker: Option<JoinHandle<()>>,
    shared: Arc<Wake>,
    deadline: Option<u64>,
}

fn raw(h: &OwnedHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

impl Timer {
    pub fn new(partition_handle: PartitionHandle, cancel: Cancel) -> Result<Self, String> {
        // SAFETY: each successful call returns a new, owned kernel handle.
        let (timer, stop) = unsafe {
            let h = CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
            .map_err(|e| format!("WHP timer creation failed: {e}"))?;
            let timer = OwnedHandle::from_raw_handle(h.0);
            let h = CreateEventW(None, true, false, PCWSTR::null())
                .map_err(|e| format!("WHP stop event failed: {e}"))?;
            (timer, OwnedHandle::from_raw_handle(h.0))
        };
        let shared = Arc::new(Wake::default());
        let state = shared.clone();
        let handles = [
            stop.as_raw_handle() as usize,
            timer.as_raw_handle() as usize,
        ];
        let worker = std::thread::Builder::new()
            .name("r86 WHP timer".into())
            .spawn(move || {
                let handles = handles.map(|h| HANDLE(h as *mut _));
                // SAFETY: Timer::drop joins before either handle or the partition
                // is released. CancelRun is the only cross-thread WHP operation.
                unsafe {
                    let mut timeout = INFINITE;
                    loop {
                        let wait = WaitForMultipleObjects(&handles, false, timeout);
                        if wait == WAIT_OBJECT_0 {
                            return;
                        }
                        if wait.0 == WAIT_OBJECT_0.0 + 1 {
                            state.fired.store(true, SeqCst);
                        } else if wait != WAIT_TIMEOUT {
                            state
                                .error
                                .store(windows::core::Error::from_thread().code().0, SeqCst);
                            state.fired.store(true, SeqCst);
                        }
                        // A cancellation can race entry into WHvRunVirtualProcessor.
                        // Keep waiting on the real timer while retrying an
                        // unobserved wake, so a new short deadline takes priority.
                        if state.running.load(SeqCst) && state.fired.load(SeqCst) {
                            let hr = cancel(partition_handle, 0, 0);
                            if hr.is_err() {
                                state.error.store(hr.0, SeqCst);
                            }
                            timeout = 1;
                        } else {
                            if state.error.load(SeqCst) != 0 {
                                return;
                            }
                            timeout = INFINITE;
                        }
                    }
                }
            })
            .map_err(|e| format!("WHP timer thread failed: {e}"))?;
        Ok(Self {
            timer,
            stop,
            worker: Some(worker),
            shared,
            deadline: None,
        })
    }

    // A port access can move the deadline earlier. Most exits can keep the
    // existing kernel timer. A late wake just causes a new clock sample.
    pub fn enter(
        &mut self,
        deadline: u64,
        remaining: impl FnOnce() -> Duration,
    ) -> Result<bool, String> {
        let error = self.shared.error.load(SeqCst);
        if error != 0 {
            return Err(format!("WHP wake failed (0x{error:08X})"));
        }
        if self.deadline != Some(deadline) {
            let relative = -(remaining().as_nanos().div_ceil(100).max(1) as i64);
            // SAFETY: the timer handle lives through this call, with no APC.
            unsafe { SetWaitableTimer(raw(&self.timer), &relative, 0, None, None, false) }
                .map_err(|e| format!("Cannot arm WHP timer: {e}"))?;
            self.deadline = Some(deadline);
        }
        self.shared.running.store(true, SeqCst);
        if self.shared.fired.swap(false, SeqCst) {
            self.leave();
            self.deadline = None;
            return Ok(false);
        }
        Ok(true)
    }

    pub fn leave(&self) {
        self.shared.running.store(false, SeqCst);
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        self.leave();
        // SAFETY: the event is owned by self and the worker only waits on it.
        unsafe {
            let _ = SetEvent(raw(&self.stop));
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::HRESULT;
    #[test]
    fn earlier_deadline_wakes_a_busy_vp_and_drop_joins() {
        static WOKEN: AtomicBool = AtomicBool::new(false);
        unsafe extern "system" fn wake(_: PartitionHandle, _: u32, _: u32) -> HRESULT {
            WOKEN.store(true, SeqCst);
            HRESULT(0)
        }
        let mut timer = Timer::new(PartitionHandle::default(), wake).unwrap();
        assert!(timer.enter(1000, || Duration::from_secs(5)).unwrap());
        timer.leave();
        assert!(timer.enter(5, || Duration::from_millis(5)).unwrap());
        let end = std::time::Instant::now() + Duration::from_secs(1);
        while !WOKEN.load(SeqCst) && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
        }
        timer.leave();
        assert!(WOKEN.load(SeqCst));
        assert!(!timer.enter(5, || Duration::ZERO).unwrap());
        drop(timer);
    }
}
