//! User address space management.

use core::ffi::CStr;

use core::sync::atomic::{AtomicBool, Ordering};

use alloc::{
    borrow::ToOwned, boxed::Box, collections::btree_map::BTreeMap, string::String, sync::Arc,
    vec::Vec,
};
use axerrno::{AxError, AxResult, LinuxError, LinuxResult};
use axfs_ng::FS_CONTEXT;
use axhal::{
    mem::virt_to_phys,
    paging::{MappingFlags, PageSize},
};
use axmm::{AddrSpace, SharedPages};
use axsync::Mutex;

/// text 页缓存开关。只对 fs_bind 系列测试启用，避免影响其他 LTP 用例。
pub static ENABLE_TEXT_CACHE: AtomicBool = AtomicBool::new(false);
use kernel_elf_parser::{ELFParser, app_stack_region};
use memory_addr::{MemoryAddr, PAGE_SIZE_4K, VirtAddr, VirtAddrRange};
use spin::lock_api::RwLock;
use xmas_elf::{ElfFile, program::SegmentData};

/// Creates a new empty user address space.
pub fn new_user_aspace_empty() -> AxResult<AddrSpace> {
    AddrSpace::new_empty(
        VirtAddr::from_usize(starry_config::USER_SPACE_BASE),
        starry_config::USER_SPACE_SIZE,
    )
}

/// If the target architecture requires it, the kernel portion of the address
/// space will be copied to the user address space.
pub fn copy_from_kernel(_aspace: &mut AddrSpace) -> AxResult {
    #[cfg(not(any(target_arch = "aarch64", target_arch = "loongarch64")))]
    {
        // ARMv8 (aarch64) and LoongArch64 use separate page tables for user space
        // (aarch64: TTBR0_EL1, LoongArch64: PGDL), so there is no need to copy the
        // kernel portion to the user page table.
        _aspace.copy_mappings_from(&axmm::kernel_aspace().lock())?;
    }
    Ok(())
}

/// Map the signal trampoline to the user address space.
pub fn map_trampoline(aspace: &mut AddrSpace) -> AxResult {
    let signal_trampoline_paddr = virt_to_phys(axsignal::arch::signal_trampoline_address().into());
    aspace.map_linear(
        starry_config::SIGNAL_TRAMPOLINE.into(),
        signal_trampoline_paddr,
        PAGE_SIZE_4K,
        MappingFlags::READ | MappingFlags::EXECUTE | MappingFlags::USER,
        PageSize::Size4K,
    )?;
    Ok(())
}

/// Map the elf file to the user address space.
///
/// # Arguments
/// - `uspace`: The address space of the user app.
/// - `elf`: The elf file.
///
/// # Returns
/// - The entry point of the user app.
fn map_elf<'a>(
    uspace: &mut AddrSpace,
    base: usize,
    elf: &'a ElfFile,
    file_key: (u64, u64),
) -> AxResult<ELFParser<'a>> {
    let elf_parser = ELFParser::new(elf, base).map_err(|_| AxError::InvalidData)?;
    let use_cache = ENABLE_TEXT_CACHE.load(Ordering::Relaxed);

    for segement in elf_parser.ph_load() {
        let seg_pad = segement.vaddr.align_offset_4k();
        assert_eq!(seg_pad, segement.offset % PAGE_SIZE_4K);
        let seg_align_size =
            (segement.memsz as usize + seg_pad + PAGE_SIZE_4K - 1) & !(PAGE_SIZE_4K - 1);
        let seg_start = segement.vaddr.align_down_4k();
        let is_text = use_cache
            && !segement.flags.contains(MappingFlags::WRITE)
            && seg_align_size >= TEXT_CACHE_MIN_SEG_SIZE;

        trace!("[map_elf] seg vaddr={:#x} memsz={:#x} align_size={:#x} flags={:?} text_cache={}",
            segement.vaddr, segement.memsz, seg_align_size, segement.flags, is_text);

        if is_text {
            let cache_key = (file_key.0, file_key.1, segement.offset, seg_align_size);
            if let Some(cached) = TEXT_PAGE_CACHE.read().get(&cache_key) {
                uspace.map_shared(
                    seg_start, seg_align_size,
                    segement.flags, Some(cached.clone()), PageSize::Size4K,
                ).map_err(|e| { error!("[map_elf] map_shared(cached) failed: {:?}", e); e })?;
                continue;
            }
            let pages = uspace.map_shared(
                seg_start, seg_align_size,
                segement.flags, None, PageSize::Size4K,
            ).map_err(|e| { error!("[map_elf] map_shared(new) failed: {:?}", e); e })?;
            let seg_data = elf.input
                .get(segement.offset..segement.offset + segement.filesz as usize)
                .ok_or(AxError::InvalidData)?;
            uspace.write(segement.vaddr, PageSize::Size4K, seg_data)?;
            TEXT_PAGE_CACHE.write().insert(cache_key, pages);
            continue;
        }
        uspace.map_alloc(
            seg_start, seg_align_size,
            segement.flags, true, PageSize::Size4K,
        ).map_err(|e| { error!("[map_elf] map_alloc failed: {:?}", e); e })?;
        let seg_data = elf.input
            .get(segement.offset..segement.offset + segement.filesz as usize)
            .ok_or(AxError::InvalidData)?;
        uspace.write(segement.vaddr, PageSize::Size4K, seg_data)?;
        #[cfg(target_arch = "loongarch64")]
        axhal::arch::flush_icache_all();
    }
    Ok(elf_parser)
}

/// ELF 只读 text 段物理页缓存。仅在 `ENABLE_TEXT_CACHE` 打开时生效。
static TEXT_PAGE_CACHE: RwLock<BTreeMap<(u64, u64, usize, usize), Arc<SharedPages>>> =
    RwLock::new(BTreeMap::new());
const TEXT_CACHE_MIN_SEG_SIZE: usize = PAGE_SIZE_4K * 4;

/// 清空 text 页缓存，释放所有缓存的物理页面。
pub fn clear_text_cache() {
    TEXT_PAGE_CACHE.write().clear();
}

static CACHED_ELF: RwLock<BTreeMap<u128, Arc<ElfFile>>> = RwLock::new(BTreeMap::new());
static CACHED_ELF_DATA: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

/// Computes a cache key from (device, inode) of a Location.
/// Using inode (not directory entry pointer) allows hardlinks to the same
/// file to share the cached ELF — important when init.sh creates hardlinks
/// of rustc/cargo in /usr/local/bin to bypass PATH search limitations.
#[inline]
fn elf_cache_key(device: u64, inode: u64) -> u128 {
    ((device as u128) << 64) | (inode as u128)
}

/// Clears the cached ELF files and frees the underlying file data.
pub fn clear_elf_cache() {
    CACHED_ELF.write().clear();
    for (ptr, len) in CACHED_ELF_DATA.lock().drain(..) {
        let slice =
            unsafe { Box::from_raw(core::ptr::slice_from_raw_parts_mut(ptr as *mut u8, len)) };
        drop(slice);
    }
}

/// Inserts an ELF file into the cache.
pub fn insert_elf_cache(path: &str) -> LinuxResult<()> {
    let fs = FS_CONTEXT.lock();
    let loc = fs.resolve(path)?;
    let file_data: Box<[u8]> = fs.read(path)?.into_boxed_slice();
    let len = file_data.len();
    let ptr = Box::into_raw(file_data);
    CACHED_ELF_DATA.lock().push((ptr as *mut u8 as usize, len));
    let leaked: &'static [u8] = unsafe { &*core::ptr::slice_from_raw_parts(ptr as *const u8, len) };
    let elf = ElfFile::new(leaked).map_err(|_| LinuxError::ENOEXEC)?;
    let key = elf_cache_key(loc.mountpoint().device(), loc.inode());
    CACHED_ELF
        .write()
        .insert(key, Arc::new(elf));
    Ok(())
}

/// 预热指定文件列表到 ext4 block cache：读取每个文件的全部内容，
/// 把对应磁盘块加载到 lwext4 block cache 中，后续读取时直接命中缓存。
///
/// 与 `insert_elf_cache` 区别：
/// - 不在内核堆永久保存文件数据，依赖 block cache 的 LRU 淘汰
/// - 不解析 ELF，只填充 block cache
/// - 由调用方提供精确文件列表，避免遍历整个目录树
///
/// 参数：
/// - `files`: 要预热的文件路径列表
/// - `max_file_size`: 单个文件最大字节数（超过则跳过，避免读巨大文件导致 OOM）
///
/// 返回：(成功预热的文件数, 总字节数)
/// Load the user app to the user address space.
///
/// # Arguments
/// - `uspace`: The address space of the user app.
/// - `args`: The arguments of the user app. The first argument is the path of the user app.
/// - `envs`: The environment variables of the user app.
///
/// # Returns
/// - The entry point of the user app.
/// - The stack pointer of the user app.
pub fn load_user_app(
    uspace: &mut AddrSpace,
    path: Option<&str>,
    args: &[String],
    envs: &[String],
) -> LinuxResult<(VirtAddr, VirtAddr, usize)> {
    let path = path
        .or_else(|| args.first().map(String::as_str))
        .ok_or(AxError::InvalidInput)?;
    // FIXME: impl `/proc/self/exe` to let busybox retry running
    if path.ends_with(".sh") {
        let new_args: Vec<String> = core::iter::once("/bin/sh".to_owned())
            .chain(args.iter().cloned())
            .collect();
        return load_user_app(uspace, None, &new_args, envs);
    }

    let (cache_key, file_key, fs_name) = {
        let loc = match FS_CONTEXT.lock().resolve(path) {
            Ok(loc) => loc,
            Err(e) => {
                axlog::warn!("[load_user_app] resolve ENOENT for '{}': {:?}", path, e);
                return Err(e.into());
            }
        };
        // CACHED_ELF key 用 (device, inode)：硬链接共享 inode → 共享缓存。
        // inode()/device() 都是廉价字段读取，不会触发磁盘 I/O。
        let inode = loc.inode();
        let device = loc.mountpoint().device();
        let cache_key = elf_cache_key(device, inode);
        // 只在 text 页缓存开启时才获取 metadata，避免非 fs_bind 场景
        // （如 lmbench）每次 exec 都额外走一次昂贵 metadata() 调用。
        let file_key = if ENABLE_TEXT_CACHE.load(Ordering::Relaxed) {
            loc.metadata()
                .ok()
                .map(|m| (m.device, m.inode))
                .unwrap_or((device, inode))
        } else {
            (0, 0)
        };
        // 捕获文件系统类型名（tmpfs/ext4/vfat），在 drop loc 后仍可使用。
        let fs_name: &'static str = match loc.filesystem().name() {
            "tmpfs" => "tmpfs",
            "ext4" => "ext4",
            "vfat" => "vfat",
            _ => "?",
        };
        // 立即释放 FS_CONTEXT 锁，避免后续 CACHED_ELF miss 路径中
        // 再次 FS_CONTEXT.lock() 造成递归死锁。
        drop(loc);
        (cache_key, file_key, fs_name)
    };
    let elf_owner = match CACHED_ELF.read().get(&cache_key) {
        Some(elf) => {
            // 命中 CACHED_ELF：工具链路径用 info 确认预热生效；busybox 等高频路径保持静默。
            if path.contains("rustup") || path.contains("ld-linux") || path.contains("cargo") {
                axlog::info!("[APP_LOAD] '{}'  fs={}  src=cached", path, fs_name);
            } else {
                axlog::debug!("[APP_LOAD] '{}'  fs={}  src=cached", path, fs_name);
            }
            Ok(elf.clone())
        }
        None => {
            let file_data = match FS_CONTEXT.lock().read(path) {
                Ok(data) => {
                    axlog::warn!("[APP_LOAD] '{}'  fs={}  src=disk  size={}", path, fs_name, data.len());
                    data
                }
                Err(e) => {
                    axlog::warn!("[load_user_app] read FAIL for '{}': err={:?}", path, e);
                    return Err(e.into());
                }
            };
            if file_data.starts_with(b"#!") {
                let head = &file_data[2..file_data.len().min(256)];
                let pos = head.iter().position(|c| *c == b'\n').unwrap_or(head.len());
                let line = core::str::from_utf8(&head[..pos]).map_err(|_| AxError::InvalidData)?;

                let mut new_args: Vec<String> = line
                    .trim()
                    .splitn(2, |c: char| c.is_ascii_whitespace())
                    .map(|s| s.trim_ascii().to_owned())
                    .collect();
                // 解释器 /bin/sh 脚本路径 原始args[1..]
                new_args.push(path.to_owned());
                new_args.extend(args.iter().skip(1).cloned());
                let new_args = new_args;
                return load_user_app(uspace, None, &new_args, envs);
            }
            Err(file_data)
        }
    };
    let elf_object = match &elf_owner {
        Ok(elf) => Ok(elf.as_ref()),
        Err(file_data) => Err(ElfFile::new(file_data).map_err(|_| LinuxError::ENOEXEC)?),
    };
    let elf = match &elf_object {
        Ok(elf) => *elf,
        Err(elf) => elf,
    };

    let ldso_entry_and_base = if let Some(header) = elf
        .program_iter()
        .find(|ph| ph.get_type() == Ok(xmas_elf::program::Type::Interp))
    {
        let ldso = match header.get_data(elf) {
            Ok(SegmentData::Undefined(data)) => data,
            _ => panic!("Invalid data in Interp Elf Program Header"),
        };
        let ldso = CStr::from_bytes_with_nul(ldso)
            .ok()
            .and_then(|it| it.to_str().ok())
            .ok_or(LinuxError::EINVAL)?;

        let (_ldso_key, _ldso_file_key, ldso_fs_name);
        {
            let ldso_loc = FS_CONTEXT.lock().resolve(ldso)?;
            let ldso_inode = ldso_loc.inode();
            let ldso_device = ldso_loc.mountpoint().device();
            _ldso_key = elf_cache_key(ldso_device, ldso_inode);
            // ld.so 也需要自己的 file_key，不能复用主二进制的，
            // 否则 TEXT_PAGE_CACHE 会把 ld.so 的 text 页错存到主二进制 key 下。
            _ldso_file_key = if ENABLE_TEXT_CACHE.load(Ordering::Relaxed) {
                ldso_loc
                    .metadata()
                    .ok()
                    .map(|m| (m.device, m.inode))
                    .unwrap_or((ldso_device, ldso_inode))
            } else {
                (0, 0)
            };
            // 捕获 ld.so 所在文件系统类型
            ldso_fs_name = match ldso_loc.filesystem().name() {
                "tmpfs" => "tmpfs",
                "ext4" => "ext4",
                "vfat" => "vfat",
                _ => "?",
            };
            // 立即释放 FS_CONTEXT 锁，避免后续 CACHED_ELF miss 路径中
            // 再次 FS_CONTEXT.lock() 造成递归死锁。
            drop(ldso_loc);
        }
        let ldso_key = _ldso_key;
        let ldso_file_key = _ldso_file_key;

        let cached_ldso = CACHED_ELF.read().get(&ldso_key).cloned();
        match cached_ldso {
            Some(elf) => {
                axlog::info!("[APP_LOAD] '{}'  fs={}  src=cached  (ld.so)", ldso, ldso_fs_name);
                let ldso_parser =
                    map_elf(uspace, starry_config::USER_INTERP_BASE, elf.as_ref(), ldso_file_key)?;
                Some((ldso_parser.entry(), ldso_parser.base()))
            }
            None => {
                let file_data: Box<[u8]> = FS_CONTEXT.lock().read(ldso)?.into_boxed_slice();
                let len = file_data.len();
                axlog::warn!("[APP_LOAD] '{}'  fs={}  src=disk  size={}  (ld.so)", ldso, ldso_fs_name, len);
                let data_ptr = Box::into_raw(file_data);
                CACHED_ELF_DATA
                    .lock()
                    .push((data_ptr as *mut u8 as usize, len));
                let leaked: &'static [u8] =
                    unsafe { &*core::ptr::slice_from_raw_parts(data_ptr as *const u8, len) };
                let ldso_elf = ElfFile::new(leaked).map_err(|_| LinuxError::ENOEXEC)?;
                let ldso_parser = map_elf(
                    uspace,
                    starry_config::USER_INTERP_BASE,
                    &ldso_elf,
                    ldso_file_key,
                )?;
                let result = Some((ldso_parser.entry(), ldso_parser.base()));
                CACHED_ELF
                    .write()
                    .insert(ldso_key, Arc::new(ldso_elf));
                result
            }
        }
    } else {
        None
    };

    let elf_parser = map_elf(uspace, uspace.base().as_usize(), elf, file_key)?;
    let entry = ldso_entry_and_base
        .map(|it| it.0)
        .unwrap_or_else(|| elf_parser.entry());
    let auxv = elf_parser
        .aux_vector(PAGE_SIZE_4K, ldso_entry_and_base.map(|it| it.1))
        .collect::<Vec<_>>();

    // TLS — 统一设 tp，动态链接程序 ld.so 后续会调整
    debug!("[TLS] setting up TLS for '{}'", path);
    let tp = elf.program_iter()
        .find(|ph| ph.get_type() == Ok(xmas_elf::program::Type::Tls))
        .map(|ph| {
            let memsz = (ph.mem_size() as usize + PAGE_SIZE_4K - 1) & !(PAGE_SIZE_4K - 1);
            let filesz = ph.file_size() as usize;
            if memsz == 0 {
                return 0;
            }
            let tls_start = uspace
                .find_free_area(
                    uspace.base(),
                    memsz,
                    VirtAddrRange::new(uspace.base(), uspace.end()),
                    PageSize::Size4K,
                )
                .map(|addr| {
                    let _ = uspace.map_alloc(
                        addr, memsz,
                        MappingFlags::READ | MappingFlags::WRITE | MappingFlags::USER,
                        true, PageSize::Size4K,
                    );
                    if filesz > 0 {
                        if let Some(data) = elf.input.get(
                            ph.offset() as usize..ph.offset() as usize + filesz,
                        ) {
                            let _ = uspace.write(addr, PageSize::Size4K, data);
                        }
                    }
                    addr.as_usize() + memsz
                })
                .unwrap_or(0);
            tls_start
        })
        .unwrap_or(0);
    debug!("[TLS] tp={:#x} for '{}'", tp, path);

    // The user stack is divided into two parts:
    // `ustack_start` -> `ustack_pointer`: It is the stack space that users actually read and write.
    // `ustack_pointer` -> `ustack_end`: It is the space that contains the arguments, environment variables and auxv passed to the app.
    //  When the app starts running, the stack pointer points to `ustack_pointer`.
    let ustack_end = VirtAddr::from_usize(starry_config::USER_STACK_TOP);
    let ustack_size = starry_config::USER_STACK_SIZE;
    let ustack_start = ustack_end - ustack_size;
    debug!(
        "Mapping user stack: {:#x?} -> {:#x?}",
        ustack_start, ustack_end
    );

    let stack_data = app_stack_region(args, envs, &auxv, ustack_start, ustack_size);
    uspace.map_alloc(
        ustack_start,
        ustack_size,
        MappingFlags::READ | MappingFlags::WRITE | MappingFlags::USER,
        true,
        PageSize::Size4K,
    )?;

    let user_sp = ustack_end - stack_data.len();
    uspace.write(user_sp, PageSize::Size4K, stack_data.as_slice())?;

    let heap_start = VirtAddr::from_usize(starry_config::USER_HEAP_BASE);
    let heap_size = starry_config::USER_HEAP_SIZE;
    uspace.map_alloc(
        heap_start,
        heap_size,
        MappingFlags::READ | MappingFlags::WRITE | MappingFlags::USER,
        false,
        PageSize::Size4K,
    )?;

    let user_sp = ustack_end - stack_data.len();

    uspace.write(user_sp, PageSize::Size4K, stack_data.as_slice())?;

    Ok((VirtAddr::from(entry), user_sp, tp))
}

#[percpu::def_percpu]
static mut ACCESSING_USER_MEM: bool = false;

/// Enables scoped access into user memory, allowing page faults to occur inside
/// kernel.
pub fn access_user_memory<R>(f: impl FnOnce() -> R) -> R {
    ACCESSING_USER_MEM.with_current(|v| {
        *v = true;
        let result = f();
        *v = false;
        result
    })
}

/// Check if the current thread is accessing user memory.
pub fn is_accessing_user_memory() -> bool {
    ACCESSING_USER_MEM.read_current()
}
