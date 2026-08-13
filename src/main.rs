//! Starry Mix OS 内核入口点
//!
//! 本文件是操作系统的主入口，负责初始化内核环境、挂载文件系统、
//! 并启动用户态的 init 进程来运行测试脚本。

// ============================================================================
// 全局属性配置
// ============================================================================

#![no_std]
// 禁用标准库链接。
// 内核运行在裸机环境，没有操作系统支持，因此无法使用 std（文件系统、线程等）。
// 只能使用 core 库（基本类型、运算等无 OS 依赖的功能）。

#![no_main]
// 禁用标准 main() 入口。
// 内核由 ArceOS runtime (axruntime) 提供启动流程，从汇编入口直接跳转到 Rust。
// 标准的 std::rt::lang_start 包装器不存在。

#![doc = include_str!("../README.md")]
// 将 README.md 内容作为 crate 文档首页。
// 运行 `cargo doc` 时，生成的文档首页会显示 README 内容。

// ============================================================================
// 外部 crate 声明
// ============================================================================

#[macro_use]
extern crate axlog;
// 引入 axlog 日志库，并导入其宏（如 info!, warn!, error! 等）。
// #[macro_use] 使得这些宏在当前模块及其子模块中可直接使用。

extern crate alloc;
// 引入 alloc 库，提供动态内存分配功能。
// 包含 String、Vec、Box、Arc 等堆分配类型。
// 注意：alloc 需要#[global_allocator] 提供，在 axalloc 模块中配置。

extern crate axruntime;
// 引入 ArceOS 运行时库。
// 提供内核启动流程：从汇编入口 → axruntime::init → 调用本文件的 main()。

// ============================================================================
// 导入依赖
// ============================================================================

use alloc::{format, string::{String, ToString}, vec::Vec};
use axfs_ng::FS_CONTEXT;


// ============================================================================
// 内部模块声明
// ============================================================================

mod entry;
// 用户态应用程序启动模块。
// 提供 run_user_app() 函数，负责加载 ELF、创建进程/线程、启动执行。

mod mm;
// 内存管理辅助模块。
// 处理内核态与用户态内存映射相关操作。

mod syscall;
// 系统调用处理模块。
// 用户态程序通过 syscall 请求内核服务（如 read、write、fork 等）。

// ============================================================================
// ELF 预缓存配置
// ============================================================================

/// 预缓存 ELF 文件列表（riscv64 架构）
///

/// RUN_TYPE → init 脚本名：1=1.sh(初赛) / 2=2.sh(决赛线上) / 3=3.sh(决赛现场)
fn init_sh_name() -> &'static str {
    match option_env!("RUN_TYPE") {
        Some("1") => "1.sh",
        Some("2") => "2.sh",
        Some("3") => "3.sh",
        _ => "2.sh",
    }
}

fn build_init_script() -> (&'static str, String) {
    let script = match init_sh_name() {
        "1.sh" => include_str!("1.sh")
            .replace("__RV_LTP_CASES__", include_str!("rv_case"))
            .replace("__LA_LTP_CASES__", include_str!("la_case")),
        "2.sh" => include_str!("2.sh").to_string(),
        "3.sh" => include_str!("3.sh").to_string(),
        _ => include_str!("2.sh").to_string(),
    };
    ("/musl/busybox", script)
}

// ============================================================================
// 内核主函数
// ============================================================================

/// 内核主入口函数
///
/// 由 axruntime 在内核启动完成后调用。执行流程：
/// 1. 创建 init 进程（所有用户进程的父进程）
/// 2. 挂载虚拟文件系统（VFS）
/// 3. 预缓存常用 ELF 文件
/// 4. 运行 init 脚本启动测试套件
///
/// 注意：此函数不会返回，内核持续运行直到系统关闭。
#[unsafe(no_mangle)]
fn main() {
    // RV 的 BuildStorm 诊断按需由测试脚本通过 `dmesg -n 4` 打开。
    // 默认只显示 error，避免其他测试阶段产生大量 warn 日志。
    #[cfg(target_arch = "riscv64")]
    axlog::set_max_level("error");
    #[cfg(target_arch = "loongarch64")]
    axlog::set_max_level("error");
    axhal::trap::set_unhandled_exception_handler(mm::log_unhandled_user_exception);
    // -------------------------------------------------------------------------
    // 步骤 1：创建 init 进程
    // -------------------------------------------------------------------------
    // 创建 PID=当前任务ID 的初始进程，作为所有用户态进程的父进程。
    // init 进程是 Unix 系统的传统，负责启动其他系统服务。
    axprocess::Process::new_init(axtask::current().id().as_u64() as _).build();

    // -------------------------------------------------------------------------
    // 步骤 2：挂载文件系统
    // -------------------------------------------------------------------------
    // 挂载所有配置的文件系统：
    // - 根文件系统（ext4 格式的测试磁盘）
    // - procfs（进程信息）
    // - tmpfs（临时文件）
    // 如果挂载失败，内核无法继续运行，直接 panic。
    starry_core::vfs::mount_all().expect("Failed to mount vfs");
    // ld.so、libgcc_s 等运行库由各 init 脚本自行设置，内核不再干预。

    // -------------------------------------------------------------------------
    // 步骤 3：设置环境变量
    // -------------------------------------------------------------------------
    // 设置传给 init 脚本的环境变量。
    // ARCH 用于区分架构；LTP_CASES 用于选择测试项；
    // RUN_TYPE 用于选择 init 脚本与比赛路线（1=初赛 1.sh / 2=决赛线上 2.sh / 3=决赛现场 3.sh）。
    let mut envs = Vec::with_capacity(7);
    envs.push(format!("ARCH={}", option_env!("ARCH").unwrap_or("unknown")));
    if let Some(cases) = option_env!("LTP_CASES") {
        if !cases.is_empty() {
            envs.push(format!("LTP_CASES={cases}"));
        }
    }
    if let Some(run_type) = option_env!("RUN_TYPE") {
        if !run_type.is_empty() {
            envs.push(format!("RUN_TYPE={run_type}"));
        }
    }
    // 2.sh / 3.sh（非 1.sh 路线）走最小串口 shell，
    // 这里先把最基本的终端环境补齐，避免 `vim`/`less`
    // 一上来就因为 `TERM` 或窗口大小缺失退化。
    if init_sh_name() != "1.sh" {
        envs.push("TERM=xterm-256color".to_string());
        envs.push("LINES=24".to_string());
        envs.push("COLUMNS=80".to_string());
    }

    // -------------------------------------------------------------------------
    // 步骤 4：读取 init 脚本
    // -------------------------------------------------------------------------
    // 按 RUN_TYPE 选择 init 脚本：1=1.sh(初赛) / 2=2.sh(决赛线上) /
    // 3=3.sh(决赛现场)。映射集中在 init_sh_name()，扩展路线只改那里。
    let (init_runner, init) = build_init_script();

    // -------------------------------------------------------------------------
    // 步骤 5：执行 init 脚本
    // -------------------------------------------------------------------------
    // Runtime detection: try busybox paths in order, avoid panic if
    // compile-time RUN_TYPE doesn't match the actual disk image.
    let busybox_path = if FS_CONTEXT.lock().resolve("/bin/busybox").is_ok() {
        "/bin/busybox"
    } else if FS_CONTEXT.lock().resolve("/musl/busybox").is_ok() {
        "/musl/busybox"
    } else if FS_CONTEXT.lock().resolve("/glibc/busybox").is_ok() {
        "/glibc/busybox"
    } else {
        init_runner
    };
    let exit_code = if init_sh_name() != "1.sh" {
        let runner = if init_sh_name() == "3.sh" { busybox_path } else { init_runner };
        warn!("Running {} init script via {}", init_sh_name(), runner);
        let args = [runner, "sh", "-c", init.as_str()]
            .map(|s| s.to_string())
            .to_vec();
        entry::run_user_app(&args, &envs)
    } else if busybox_path == "/bin/busybox" {
        info!("Running busybox interactive shell");
        let args = ["/bin/busybox", "sh", "-i"]
            .map(|s| s.to_string())
            .to_vec();
        entry::run_user_app(&args, &envs)
    } else {
        info!("Running init script via {busybox_path}");
        let args = [busybox_path, "sh", "-c", init.as_str()]
            .map(|s| s.to_string())
            .to_vec();
        entry::run_user_app(&args, &envs)
    };

    // -------------------------------------------------------------------------
    // 步骤 7：报告执行结果
    // -------------------------------------------------------------------------
    // init 脚本完成后，打印退出码。
    // 正常情况下 init 会持续运行，不会退出。
    info!("Init script exited with code: {:?}", exit_code);
}
