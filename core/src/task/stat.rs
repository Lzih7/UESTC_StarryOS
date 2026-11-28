use alloc::{borrow::ToOwned, fmt, string::String};
use axerrno::LinuxResult;
use axprocess::Thread;
use axsignal::Signo;
use axtask::TaskState;

use crate::task::{ProcessData, ThreadData};

/// Represents the `/proc/[pid]/stat` file.
///
/// See ['https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html'] for details.
#[allow(missing_docs)]
#[derive(Default)]
pub struct TaskStat {
    pub pid: u32,
    pub comm: String,
    pub state: char,
    pub ppid: u32,
    pub pgrp: u32,
    pub session: u32,
    pub tty_nr: u32,
    pub tpgid: u32,
    pub flags: u32,
    pub minflt: u64,
    pub cminflt: u64,
    pub majflt: u64,
    pub cmajflt: u64,
    pub utime: u64,
    pub stime: u64,
    pub cutime: u64,
    pub cstime: u64,
    pub priority: i32,
    pub nice: i32,
    pub num_threads: u32,
    pub itrealvalue: u32,
    pub starttime: u64,
    pub vsize: u64,
    pub rss: i64,
    pub rsslim: u64,
    pub start_code: u64,
    pub end_code: u64,
    pub start_stack: u64,
    pub kstk_esp: u64,
    pub kstk_eip: u64,
    pub signal: u32,
    pub blocked: u32,
    pub sigignore: u32,
    pub sigcatch: u32,
    pub wchan: u64,
    pub nswap: u64,
    pub cnswap: u64,
    pub exit_signal: u8,
    pub processor: u32,
    pub rt_priority: u32,
    pub policy: u32,
    pub delayacct_blkio_ticks: u64,
    pub guest_time: u64,
    pub cguest_time: u64,
    pub start_data: u64,
    pub end_data: u64,
    pub start_brk: u64,
    pub arg_start: u64,
    pub arg_end: u64,
    pub env_start: u64,
    pub env_end: u64,
    pub exit_code: i32,
}
impl TaskStat {
    /// Create a new `TaskStat` from a [`Thread`].
    pub fn from_thread(thread: &Thread) -> LinuxResult<Self> {
        let process = thread.process();
        let task = thread.data::<ThreadData>().unwrap().get_task()?;
        let proc_data = process.data::<ProcessData>().unwrap();

        let pid = process.pid();
        let comm = task.name();
        let comm = comm[..comm.len().min(16)].to_owned();
        let state = match task.state() {
            TaskState::Running => 'R',
            // 中文注释：LTP 的 shell 框架会轮询 `/proc/<pid>/stat` 第三列，
            // 只要看到后台定时器进程进入可睡眠状态 `S` 才继续执行。
            // 当前内核没有更细的“可运行但未上 CPU”和“可中断睡眠”区分，
            // 如果把 `Ready` 也导出成 `R`，这类轮询会长时间卡住。
            // 这里先按 Linux 用户态兼容需求，把未运行中的普通任务统一映射到 `S`。
            TaskState::Ready | TaskState::Blocked => 'S',
            TaskState::Exited => 'Z',
        };
        let ppid = process.parent().map_or(0, |p| p.pid());
        let pgrp = process.group().pgid();
        let session = process.group().session().sid();
        let nice = proc_data.nice.load(core::sync::atomic::Ordering::Relaxed);
        Ok(Self {
            // 与 Linux 一致：普通进程的 priority 列为 20 + nice。
            priority: 20 + nice,
            nice,
            pid,
            comm: comm.to_owned(),
            state,
            ppid,
            pgrp,
            session,
            num_threads: process.threads().len() as u32,
            exit_signal: proc_data.exit_signal.unwrap_or(Signo::SIGCHLD) as u8,
            exit_code: proc_data.exit_status(process),
            ..Default::default()
        })
    }
}

impl fmt::Display for TaskStat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            pid,
            comm,
            state,
            ppid,
            pgrp,
            session,
            tty_nr,
            tpgid,
            flags,
            minflt,
            cminflt,
            majflt,
            cmajflt,
            utime,
            stime,
            cutime,
            cstime,
            priority,
            nice,
            num_threads,
            itrealvalue,
            starttime,
            vsize,
            rss,
            rsslim,
            start_code,
            end_code,
            start_stack,
            kstk_esp,
            kstk_eip,
            signal,
            blocked,
            sigignore,
            sigcatch,
            wchan,
            nswap,
            cnswap,
            exit_signal,
            processor,
            rt_priority,
            policy,
            delayacct_blkio_ticks,
            guest_time,
            cguest_time,
            start_data,
            end_data,
            start_brk,
            arg_start,
            arg_end,
            env_start,
            env_end,
            exit_code,
        } = self;
        writeln!(
            f,
            "{pid} ({comm}) {state} {ppid} {pgrp} {session} {tty_nr} {tpgid} {flags} {minflt} {cminflt} {majflt} {cmajflt} {utime} {stime} {cutime} {cstime} {priority} {nice} {num_threads} {itrealvalue} {starttime} {vsize} {rss} {rsslim} {start_code} {end_code} {start_stack} {kstk_esp} {kstk_eip} {signal} {blocked} {sigignore} {sigcatch} {wchan} {nswap} {cnswap} {exit_signal} {processor} {rt_priority} {policy} {delayacct_blkio_ticks} {guest_time} {cguest_time} {start_data} {end_data} {start_brk} {arg_start} {arg_end} {env_start} {env_end} {exit_code}",
        )
    }
}
