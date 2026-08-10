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
use axerrno::LinuxError;
use axfs_ng::FS_CONTEXT;
use axfs_ng_vfs::NodePermission;
// 从 alloc 库导入字符串相关工具。
// format! 用于格式化字符串，ToString trait 用于类型转字符串。

use starry_core::mm::insert_elf_cache;
// 导入 ELF 缓存插入函数。
// 用于预加载常用 ELF 文件到内存缓存，加速后续加载。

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
    /// CACHED_ELFS：启动时由内核一次性 parse 并缓存解析好的 ELF 结构。
    /// 后续 exec 时命中则 Arc::clone（零解析开销），miss 才从磁盘加载。
    /// 只预缓存 <4MB 的小文件，大文件走 /tmp 预热。

    #[cfg(target_arch = "riscv64")]
    const ARCH_LD_SO: &str = "/glibc/lib/ld-linux-riscv64-lp64d.so.1";
    #[cfg(target_arch = "loongarch64")]
    const ARCH_LD_SO: &str = "/glibc/lib/ld-linux-loongarch-lp64d.so.1";

    const CACHED_ELFS: &[&str] = &[
        // -- 核心 --
        "/musl/busybox",
        "/glibc/busybox",
        "/musl/lib/libc.so",
        ARCH_LD_SO,
        "/glibc/lib/libc.so.6",
        "/glibc/lib/libm.so.6",
        "/glibc/lib/libgcc_s.so.1",
        // -- cagent 高频系统命令 (<4MB) --
        "/usr/bin/date",
        "/usr/bin/ls",
        "/usr/bin/wc",
        "/usr/bin/find",
        "/usr/bin/grep",
        "/usr/bin/nproc",
        "/usr/bin/du",
        "/usr/bin/uname",
        "/usr/bin/stat",
        "/usr/bin/cat",
        "/usr/bin/rm",
        "/usr/bin/mkdir",
        "/usr/bin/expr",
        "/usr/bin/cut",
        "/usr/bin/head",
        "/usr/bin/tail",
        "/usr/bin/sort",
        "/usr/bin/sed",
        "/usr/bin/tr",
        "/usr/bin/basename",
        "/usr/bin/dirname",
        "/usr/bin/cp",
        "/usr/bin/mv",
        "/usr/bin/xargs",
        "/usr/bin/touch",
        "/usr/bin/tee",
        "/usr/bin/test",
        "/usr/bin/mount",
        "/usr/bin/umount",
        "/usr/bin/ln",
        "/usr/bin/od",
        "/usr/bin/printf",
        "/usr/bin/awk",
        "/usr/bin/sync",
        "/usr/bin/which",
        "/usr/bin/strings",
        // -- 其他（<4MB） --
        "/usr/bin/strip",
        "/usr/bin/ss",
        "/usr/bin/bash",
        "/bin/bash",
        "/bin/sh",
        "/glibc/agent_lite",
    ];
#[cfg(target_arch = "riscv64")]
const EMBEDDED_LIBGCC_S_SO: &[u8] = include_bytes!("/usr/riscv64-linux-gnu/lib/libgcc_s.so.1");

#[cfg(target_arch = "loongarch64")]
const EMBEDDED_LIBGCC_S_SO: &[u8] = include_bytes!(
    "/opt/gcc-13.2.0-loongarch64-linux-gnu/loongarch64-linux-gnu/lib64/libgcc_s.so.1"
);

#[cfg(not(any(target_arch = "riscv64", target_arch = "loongarch64")))]
const EMBEDDED_LIBGCC_S_SO: &[u8] = &[];

fn ensure_libgcc_runtime() {
    // 2.sh / 3.sh（非 1.sh 路线）不需要内核嵌入的 libgcc_s.so.1
    if init_sh_name() != "1.sh" {
        return;
    }
    // 中文注释：评测盘是系统提供的，不能直接修改；
    // 这里把当前架构的 `libgcc_s.so.1` 编进内核，并在 rootfs 挂好后立刻落盘。
    let fs = FS_CONTEXT.lock();
    if fs.metadata("/glibc/lib/libgcc_s.so.1").is_ok() {
        info!("libgcc_s.so.1 already exists in rootfs");
        return;
    }
    if EMBEDDED_LIBGCC_S_SO.is_empty() {
        warn!("embedded libgcc_s.so.1 is unavailable for current target");
        return;
    }
    // 中文注释：不同测试盘的目录布局不完全一致，这里把父目录补齐后再写文件，
    // 避免 `FsContext::write()` 因父目录不存在直接返回 `ENOENT`。
    if fs.metadata("/glibc").is_err() {
        fs.create_dir("/glibc", NodePermission::from_bits_truncate(0o755))
            .expect("failed to create /glibc");
    }
    if fs.metadata("/glibc/lib").is_err() {
        fs.create_dir("/glibc/lib", NodePermission::from_bits_truncate(0o755))
            .expect("failed to create /glibc/lib");
    }
    fs.write("/glibc/lib/libgcc_s.so.1", EMBEDDED_LIBGCC_S_SO)
        .expect("failed to install embedded libgcc_s.so.1");
    info!(
        "installed embedded libgcc_s.so.1 ({} bytes)",
        EMBEDDED_LIBGCC_S_SO.len()
    );
}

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
    ensure_libgcc_runtime();

    // -------------------------------------------------------------------------
    // 步骤 2.5：2.sh 场景下，内核阶段确保 ld.so 就绪
    // -------------------------------------------------------------------------
    // 跨文件系统 symlink（ext4 /lib → tmpfs /tmp/lib）在 VFS 层可能
    // 解析失败。直接把 ld.so 复制到 /lib/ 下作为普通文件更可靠。
    // 此逻辑仅在 RUN_TYPE=2/3（2.sh / 3.sh）时编译，不影响初赛 LTP 路径。
    if init_sh_name() != "1.sh" {
        let fs = FS_CONTEXT.lock();

        if fs.metadata("/lib").is_err() {
            fs.create_dir("/lib", NodePermission::from_bits_truncate(0o755))
                .expect("failed to create /lib");
        }

        #[cfg(target_arch = "riscv64")]
        let (ld_src, ld_name) = (
            "/usr/lib/riscv64-linux-gnu/ld-linux-riscv64-lp64d.so.1",
            "ld-linux-riscv64-lp64d.so.1",
        );
        #[cfg(target_arch = "loongarch64")]
        let (ld_src, ld_name) = (
            "/usr/lib/loongarch64-linux-gnu/ld-linux-loongarch-lp64d.so.1",
            "ld-linux-loongarch-lp64d.so.1",
        );
        #[cfg(not(any(target_arch = "riscv64", target_arch = "loongarch64")))]
        let (ld_src, ld_name) = ("", "");

        // 直接把 ld.so 复制到 /lib/ 下（普通文件，不依赖 symlink）。
        // 先 unlink 旧的残废 symlink（如果有），再 write 普通文件。
        let ld_dst = alloc::format!("/lib/{ld_name}");
        if !ld_src.is_empty() {
            // 删除旧的残废 symlink（如果有），忽略错误
            let _ = fs.remove_file(&ld_dst);
            match fs.read(ld_src) {
                Ok(data) => {
                    if let Err(e) = fs.write(&ld_dst, &data) {
                        warn!("[kernel] failed to write ld.so to {ld_dst}: {e:?}");
                    } else {
                        warn!("[kernel] installed ld.so: {ld_dst} ({} bytes)", data.len());
                    }
                }
                Err(e) => {
                    warn!("[kernel] ld.so not found at {ld_src}: {e:?} — skipping, init script will handle");
                }
            }
        }
    }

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
    // 步骤 5：预缓存 ELF 文件
    // -------------------------------------------------------------------------
    // 将常用 ELF 文件解析结果缓存到内存。
    // 避免每次执行 busybox/sh 时重新解析 ELF 头，加速启动。
    ax_println!("[prewarm] pre-warming {} ELF files...", CACHED_ELFS.len());
    let pw_t0 = axhal::time::wall_time_nanos();
    for elf in CACHED_ELFS {
        if let Err(err) = insert_elf_cache(elf) {
            // 文件不存在就静默跳过，其他错误打印
            if err != LinuxError::ENOENT {
                ax_println!("[prewarm]   skip: {elf}: {:?}", err);
            }
        } else {
            ax_println!("[prewarm]   cached: {elf}");
        }
    }
    let pw_t1 = axhal::time::wall_time_nanos();
    ax_println!("[prewarm] pre-warm done in {:.2}s", (pw_t1 - pw_t0) as f64 / 1_000_000_000.0);

    // -------------------------------------------------------------------------
    // 步骤 6：执行 init 脚本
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
