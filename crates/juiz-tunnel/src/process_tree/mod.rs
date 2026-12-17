//! A child process taken together with everything it starts, so that all of them can be ended at once and a
//! listening socket can be traced back to them. A process group on Unix, a Job Object on Windows.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub(crate) use unix::ProcessTree;
#[cfg(windows)]
pub(crate) use windows::ProcessTree;

#[cfg(all(test, unix))]
pub(crate) use unix::lists_listener;
