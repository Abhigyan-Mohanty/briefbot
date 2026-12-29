//! What must be undone however the program ends: the model we started, the power profile, open browsers.
//! Signals are taken by one thread, which does this and exits.
use crate::common::{flush, lock, run, set_quitting};
use crate::llm::{self, Cancel, Proc};
use std::cell::Cell;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicI32, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

pub static MODEL: Mutex<Option<Arc<Proc>>> = Mutex::new(None);
pub static POWER: Mutex<Option<String>> = Mutex::new(None);
pub static BROWSERS: Mutex<Vec<i32>> = Mutex::new(vec![]);
type Last = Box<dyn FnOnce() + Send>;
static LAST: Mutex<Option<Last>> = Mutex::new(None);

/// What Ctrl+C does: end the program (after cleaning up), leave the prompt, or stop the answer.
pub const INT_EXIT: u8 = 0;
pub const INT_PROMPT: u8 = 1;
pub const INT_ANSWER: u8 = 2;
pub static ON_INT: AtomicU8 = AtomicU8::new(INT_EXIT);
pub static ANSWER: Mutex<Option<Arc<Cancel>>> = Mutex::new(None);
static WAKE: AtomicI32 = AtomicI32::new(-1);

thread_local! { static SIGNAL_THREAD: Cell<bool> = const { Cell::new(false) }; }
pub fn on_signal_thread() -> bool {
    SIGNAL_THREAD.get()
}

/// Runs once, before anything else is cleaned up.
pub fn at_end(f: Last) {
    *lock(&LAST) = Some(f);
}

pub fn stop_model() {
    let p = lock(&MODEL).take();
    if let Some(p) = p {
        llm::stop_server(&p);
    }
}
pub fn restore_power() {
    let p = lock(&POWER).take();
    if let Some(p) = p {
        let _ = run(&["powerprofilesctl", "set", &p], 5);
    }
}
pub fn all() {
    let last = lock(&LAST).take();
    if let Some(f) = last {
        f();
    }
    for pid in lock(&BROWSERS).drain(..) {
        // SAFETY: plain kill of the process group we started.
        unsafe { libc::kill(-pid, libc::SIGTERM) };
    }
    stop_model();
    restore_power();
}
pub fn exit(code: i32) -> ! {
    all();
    flush();
    std::process::exit(code)
}

/// The end of a pipe that becomes readable when Ctrl+C is pressed at the prompt.
pub fn wake_fd() -> RawFd {
    static R: AtomicI32 = AtomicI32::new(-1);
    if R.load(Ordering::SeqCst) < 0 {
        let mut p = [0; 2];
        // SAFETY: pipe2 fills the two descriptors.
        unsafe { libc::pipe2(p.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
        R.store(p[0], Ordering::SeqCst);
        WAKE.store(p[1], Ordering::SeqCst);
    }
    R.load(Ordering::SeqCst)
}

pub fn watch_signals() {
    crate::signals::watch(&[libc::SIGINT, libc::SIGTERM, libc::SIGHUP], |sig| {
        SIGNAL_THREAD.set(true);
        if sig == libc::SIGINT {
            match ON_INT.load(Ordering::SeqCst) {
                INT_PROMPT => {
                    // SAFETY: writes one byte to our own pipe.
                    unsafe { libc::write(WAKE.load(Ordering::SeqCst), b"x".as_ptr().cast(), 1) };
                    return;
                }
                INT_ANSWER => {
                    if let Some(c) = &*lock(&ANSWER) {
                        c.set();
                    }
                    return;
                }
                _ => {}
            }
        }
        set_quitting();
        exit(if sig == libc::SIGINT { 130 } else { 1 });
    });
}
