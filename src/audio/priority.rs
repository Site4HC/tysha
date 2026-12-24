//! Asks Windows to treat a thread as an audio thread (MMCSS). Without it a busy processor
//! can delay the thread by 30 ms, which is more than the sound that waits in the buffers.

//!
//! This is the only module with `unsafe`. Rust has no safe way to call these two functions
//! of Windows, and the library that wraps them has a license (MPL-2.0) that we avoid.

use std::io;
use std::thread::{self, ThreadId};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
};

/// One of the tasks that Windows knows, ends with a zero. Not a `String`, because the
/// callbacks may not allocate memory.
static TASK: [u16; 10] = wide(b"Pro Audio\0");

const fn wide<const N: usize>(ascii: &[u8; N]) -> [u16; N] {
    let mut wide = [0; N];
    let mut i = 0;
    while i < N {
        wide[i] = ascii[i] as u16;
        i += 1;
    }
    wide
}

/// The thread is an audio thread until this is dropped.
#[derive(Debug)]
pub struct AudioPriority {
    /// `HANDLE` as a number, so that this can live inside an audio callback.
    handle: usize,
    thread: ThreadId,
}

impl AudioPriority {
    /// For the current thread.
    pub fn raise() -> io::Result<Self> {
        Self::raise_as(&TASK)
    }

    fn raise_as(task: &[u16]) -> io::Result<Self> {
        assert_eq!(task.last(), Some(&0));
        let mut index = 0;
        // SAFETY: `task` ends with a zero, so Windows does not read past it. Both pointers
        // are only used during the call.
        let handle = unsafe { AvSetMmThreadCharacteristicsW(task.as_ptr(), &mut index) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            handle: handle as usize,
            thread: thread::current().id(),
        })
    }
}

impl Drop for AudioPriority {
    fn drop(&mut self) {
        // Only the same thread may give the priority back. On any other there is nothing
        // to do: Windows forgets the priority together with its thread.
        if thread::current().id() == self.thread {
            // SAFETY: the handle is from `raise_as`, and it is given back only once.
            unsafe { AvRevertMmThreadCharacteristics(self.handle as HANDLE) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_of_windows_is_an_error() {
        assert!(AudioPriority::raise_as(&wide(b"No such task\0")).is_err());
    }

    /// The computers of the CI may refuse, but nothing may crash.
    #[test]
    fn can_be_raised_again_after_a_drop() {
        let first = AudioPriority::raise().map(drop);
        let second = AudioPriority::raise().map(drop);
        println!("{first:?} {second:?}");
        assert_eq!(first.is_ok(), second.is_ok());
    }

    #[test]
    fn drop_on_another_thread_does_not_crash() {
        if let Ok(priority) = AudioPriority::raise() {
            std::thread::spawn(move || drop(priority)).join().unwrap();
        }
    }
}
