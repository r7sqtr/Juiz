use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;

use tokio::process::{Child, Command};
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
};
use windows_sys::Win32::Networking::WinSock::AF_INET;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const TABLE_ATTEMPTS: usize = 5;
const WORD: usize = size_of::<u32>();
const ROW_WORDS: usize = size_of::<MIB_TCPROW_OWNER_PID>() / WORD;

/// The Job Object a child runs in. Processes it starts join the job, and the system ends all of them when the job's
/// only handle closes.
pub(crate) struct ProcessTree {
    job: OwnedHandle,
}

impl ProcessTree {
    /// Makes `command` start without a console window, which a console program started from a GUI app would open.
    pub(crate) fn prepare(command: &mut Command) {
        command.creation_flags(CREATE_NO_WINDOW);
    }

    /// Puts a child that was just started into a job of its own.
    pub(crate) fn adopt(child: &mut Child) -> io::Result<Self> {
        let job = create_job()?;
        if let Some(process) = child.raw_handle() {
            let assigned = unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) };
            if assigned == 0 {
                let error = io::Error::last_os_error();
                if child.try_wait()?.is_none() {
                    return Err(error);
                }
            }
        }
        Ok(Self { job })
    }

    /// Ends every process in the job. Windows has no request to exit that reaches programs without a window.
    pub(crate) fn request_exit(&self) {
        self.kill();
    }

    /// Ends every process in the job at once.
    pub(crate) fn kill(&self) {
        unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) };
    }

    /// Always `false`: terminating the job leaves no process to wait for.
    pub(crate) fn is_alive(&self) -> bool {
        false
    }

    /// Whether every process listening on `127.0.0.1:port` belongs to the job, and there is at least one.
    pub(crate) async fn owns_listener(&self, port: u16) -> Result<bool, crate::SshTunnelError> {
        let owners = listener_processes(port)?;
        Ok(!owners.is_empty() && owners.into_iter().all(|process| self.contains(process)))
    }

    fn contains(&self, process_id: u32) -> bool {
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
        if process.is_null() {
            return false;
        }
        let process = unsafe { OwnedHandle::from_raw_handle(process) };
        let mut result = 0;
        let answered = unsafe { IsProcessInJob(process.as_raw_handle(), self.job.as_raw_handle(), &mut result) };
        answered != 0 && result != 0
    }
}

fn create_job() -> io::Result<OwnedHandle> {
    let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    if job.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = unsafe { OwnedHandle::from_raw_handle(job) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let size = u32::try_from(size_of_val(&limits)).map_err(io::Error::other)?;
    let limited = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            ptr::from_ref(&limits).cast::<c_void>(),
            size,
        )
    };
    if limited == 0 { Err(io::Error::last_os_error()) } else { Ok(job) }
}

/// The ids of the processes listening on exactly `127.0.0.1:port`.
fn listener_processes(port: u16) -> io::Result<Vec<u32>> {
    let table = listener_table()?;
    let address = u32::from_ne_bytes([127, 0, 0, 1]);
    let network_port = u32::from(port.to_be());
    let count = table.first().map_or(Ok(0), |count| usize::try_from(*count)).map_err(io::Error::other)?;
    let (rows, _) = table.get(1..).unwrap_or_default().as_chunks::<ROW_WORDS>();
    Ok(rows
        .iter()
        .take(count)
        .filter(|[_, local_address, local_port, ..]| *local_address == address && *local_port & 0xFFFF == network_port)
        .map(|[.., owner]| *owner)
        .collect())
}

/// The system's IPv4 listener table as the words of a `MIB_TCPTABLE_OWNER_PID`: the row count, then the rows.
fn listener_table() -> io::Result<Vec<u32>> {
    let mut words: Vec<u32> = Vec::new();
    for _ in 0..TABLE_ATTEMPTS {
        let mut size = u32::try_from(words.len() * WORD).map_err(io::Error::other)?;
        let buffer = if words.is_empty() { ptr::null_mut() } else { words.as_mut_ptr().cast::<c_void>() };
        let status = unsafe { GetExtendedTcpTable(buffer, &mut size, 0, u32::from(AF_INET), TCP_TABLE_OWNER_PID_LISTENER, 0) };
        match status {
            NO_ERROR if !words.is_empty() => return Ok(words),
            NO_ERROR | ERROR_INSUFFICIENT_BUFFER => {
                let needed = usize::try_from(size).map_err(io::Error::other)?.div_ceil(WORD);
                words = vec![0; needed.max(1) + ROW_WORDS * 8];
            }
            code => return Err(i32::try_from(code).map_or_else(io::Error::other, io::Error::from_raw_os_error)),
        }
    }
    Err(io::Error::other("the list of listening ports kept changing"))
}
