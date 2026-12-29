//! Signals taken by one ordinary thread, where any code may run.
use std::sync::atomic::{AtomicI32, Ordering};

static PIPE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn note(sig: i32) {
    // SAFETY: write is allowed in a signal handler, and errno is put back for the code that was interrupted.
    unsafe {
        let errno = *libc::__errno_location();
        libc::write(PIPE.load(Ordering::SeqCst), (&raw const sig).cast(), 4);
        *libc::__errno_location() = errno;
    }
}

/// Calls `each` with every one of these signals that arrives. (Handlers, not a blocked signal mask: programs
/// started from here would inherit the mask and never see SIGTERM.)
pub fn watch(signals: &[i32], mut each: impl FnMut(i32) + Send + 'static) {
    let mut p = [0; 2];
    // SAFETY: pipe2 fills the two descriptors; the action is zeroed, then filled in.
    unsafe {
        if libc::pipe2(p.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return;
        }
        PIPE.store(p[1], Ordering::SeqCst);
        let mut act: libc::sigaction = std::mem::zeroed();
        act.sa_sigaction = note as extern "C" fn(i32) as usize;
        act.sa_flags = libc::SA_RESTART;
        for s in signals {
            libc::sigaction(*s, &act, std::ptr::null_mut());
        }
    }
    std::thread::spawn(move || loop {
        let mut sig = 0i32;
        // SAFETY: reads into an i32; writes this small to a pipe arrive whole.
        if unsafe { libc::read(p[0], (&raw mut sig).cast(), 4) } == 4 {
            each(sig);
        }
    });
}
