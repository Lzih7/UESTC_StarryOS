//! User address space management.

use core::ffi::CStr;

use alloc::{
    borrow::ToOwned, format, string::String, sync::Arc,
    vec, vec::Vec,
};
use axerrno::{AxError, AxResult, LinuxError, LinuxResult};
use axfs_ng::{FS_CONTEXT, FileFlags};
use axhal::{
    mem::virt_to_phys,
    paging::{MappingFlags, PageSize},
};
use axmm::AddrSpace;

use kernel_elf_parser::{ELFParser, app_stack_region};
use memory_addr::{MemoryAddr, PAGE_SIZE_4K, VirtAddr, VirtAddrRange};
use xmas_elf::{ElfFile, program::SegmentData};

fn is_debug_build_script(path: &str) -> bool {
    (path.contains("/work/tgoskits/target/debug/build/")
        || path.contains("/work/macrocheck-target/debug/build/"))
        && path.ends_with("/build-script-build")
}

fn is_mutable_cargo_target_path(path: &str) -> bool {
    path.contains("/work/tgoskits/target/") || path.contains("/work/macrocheck-target/")
}

type FileReadFn = Arc<dyn Fn(u64, &mut [u8]) + Send + Sync>;

fn build_direct_file_reader(path: &str) -> LinuxResult<FileReadFn> {
    let location = {
        let fs = FS_CONTEXT.lock();
        fs.resolve(path)?
    };
    Ok(Arc::new(move |offset, buf| {
        let mut file = axfs_ng::File::new(location.clone(), FileFlags::READ);
        let mut done = 0usize;
        while done < buf.len() {
            match file.read_at(&mut buf[done..], offset + done as u64) {
                Ok(0) => {
                    buf[done..].fill(0);
                    break;
                }
                Ok(n) => done += n,
                Err(_) => {
                    buf[done..].fill(0);
                    break;
                }
            }
        }
    }))
}

fn read_exact_at_direct(
    file: &mut axfs_ng::File<axsync::RawMutex>,
    off: u64,
    len: usize,
) -> Option<Vec<u8>> {
    if len == 0 {
        return Some(Vec::new());
    }
    let mut buf = vec![0u8; len];
    let n = file.read_at(&mut buf, off).ok()?;
    if n != len {
        return None;
    }
    Some(buf)
}

fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let end = off.checked_add(2)?;
    Some(u16::from_le_bytes(buf.get(off..end)?.try_into().ok()?))
}

fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    Some(u32::from_le_bytes(buf.get(off..end)?.try_into().ok()?))
}

fn read_u64_le(buf: &[u8], off: usize) -> Option<u64> {
    let end = off.checked_add(8)?;
    Some(u64::from_le_bytes(buf.get(off..end)?.try_into().ok()?))
}

fn elf_section_name<'a>(shstr: &'a [u8], name_off: usize) -> Option<&'a str> {
    let tail = shstr.get(name_off..)?;
    let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
    core::str::from_utf8(&tail[..end]).ok()
}

fn log_build_script_exec_probe(path: &str) {
    if !is_debug_build_script(path) {
        return;
    }
    let summary = (|| {
        let location = {
            let fs = FS_CONTEXT.lock();
            fs.resolve(path).ok()?
        };
        let mut file = axfs_ng::File::new(location, FileFlags::READ);
        let size = file.metadata().ok()?.size;
        let ehdr = read_exact_at_direct(&mut file, 0, 64)?;
        if &ehdr[..4] != b"\x7fELF" {
            return Some(format!("valid_elf=false size={} head={:02x?}", size, &ehdr[..8.min(ehdr.len())]));
        }
        let (shoff, shentsize, shnum, shstrndx) = (
            read_u64_le(&ehdr, 0x28)?,
            read_u16_le(&ehdr, 0x3a)?,
            read_u16_le(&ehdr, 0x3c)?,
            read_u16_le(&ehdr, 0x3e)?,
        );
        if shentsize == 0 || shnum == 0 || shstrndx >= shnum {
            return Some(format!(
                "size={} shoff={:#x} shentsize={} shnum={} shstrndx={}",
                size, shoff, shentsize, shnum, shstrndx
            ));
        }
        let sht = read_exact_at_direct(&mut file, shoff, shentsize as usize * shnum as usize)?;
        let shstr = {
            let off = shstrndx as usize * shentsize as usize;
            let entry = sht.get(off..off + shentsize as usize)?;
            read_exact_at_direct(
                &mut file,
                read_u64_le(entry, 0x18)?,
                read_u64_le(entry, 0x20)? as usize,
            )?
        };
        let mut interp_found = false;
        let mut dynamic_found = false;
        let mut verneed_found = false;
        let mut verneed_version = None;
        let mut verneed_head = None;
        for idx in 0..shnum as usize {
            let off = idx * shentsize as usize;
            let entry = sht.get(off..off + shentsize as usize)?;
            let name = elf_section_name(&shstr, read_u32_le(entry, 0)? as usize)?;
            let sec_off = read_u64_le(entry, 0x18)?;
            let sec_size = read_u64_le(entry, 0x20)?;
            match name {
                ".interp" => interp_found = true,
                ".dynamic" => dynamic_found = true,
                ".gnu.version_r" => {
                    verneed_found = true;
                    let head = read_exact_at_direct(&mut file, sec_off, (sec_size as usize).min(8))?;
                    verneed_version = read_u16_le(&head, 0);
                    verneed_head = Some(head);
                }
                _ => {}
            }
        }
        Some(format!(
            "size={} interp={} dynamic={} verneed_found={} verneed_version={:?} verneed_head={:02x?}",
            size, interp_found, dynamic_found, verneed_found, verneed_version, verneed_head
        ))
    })();
    match summary {
        Some(summary) => warn!("[BUILD_SCRIPT_EXEC] path={} {}", path, summary),
        None => warn!("[BUILD_SCRIPT_EXEC] path={} summary=unavailable", path),
    }
}

fn user_tls_pre_space() -> usize {
    if cfg!(any(target_arch = "riscv64", target_arch = "loongarch64")) {
        // glibc on these arches keeps the thread descriptor (`struct pthread`)
        // plus `tcbhead_t` before tp. On riscv64, early static-glibc startup
        // can already address roughly 0x4820 bytes below tp via THREAD_SELF,
        // so a 0x4000 pre-TCB area still leaves that access below the mapped
        // region. Keep a larger cushion here and place tp farther from the
        // low unmapped hole.
        0x8000
    } else {
        0
    }
}

fn user_tls_tcbhead_size() -> usize {
    if cfg!(any(target_arch = "riscv64", target_arch = "loongarch64")) {
        16 // two pointers: dtv, private
    } else {
        0
    }
}

fn user_tls_dtv_size() -> usize {
    if cfg!(any(target_arch = "riscv64", target_arch = "loongarch64")) {
        48 // dtv[-1].counter + dtv[0].counter + dtv[1].pointer
    } else {
        0
    }
}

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
    cache: Option<&Arc<crate::page_cache::FilePageCache>>,
    reader: &FileReadFn,
) -> AxResult<ELFParser<'a>> {
    let elf_parser = ELFParser::new(elf, base).map_err(|_| AxError::InvalidData)?;

    for segement in elf_parser.ph_load() {
        let seg_pad = segement.vaddr.align_offset_4k();
        assert_eq!(seg_pad, segement.offset % PAGE_SIZE_4K);
        let seg_align_size =
            (segement.memsz as usize + seg_pad + PAGE_SIZE_4K - 1) & !(PAGE_SIZE_4K - 1);
        let seg_start = segement.vaddr.align_down_4k();
        let is_ro = !segement.flags.contains(MappingFlags::WRITE);
        // File byte offset corresponding to `seg_start` (the page-aligned start).
        let file_off = segement.offset - seg_pad;

        // Read-only segment (text/rodata) backed by the page cache, with no
        // bss (filesz == memsz): map it shared + demand-paged from the cache.
        // No eager read, no per-process copy; multiple execs share the frames.
        if is_ro
            && cache.is_some()
            && segement.filesz > 0
            && segement.filesz == segement.memsz
            && axhal::arch::user_elf_segment_uses_filecache(segement.flags)
        {
            let provider: Arc<dyn axmm::FilePageProvider> = cache.unwrap().clone();
            uspace
                .map_filecache(
                    seg_start,
                    seg_align_size,
                    segement.flags,
                    provider,
                    file_off,
                    PageSize::Size4K,
                    Some(cache.unwrap().debug_path_arc()),
                )
                .map_err(|e| {
                    error!("[map_elf] map_filecache failed: {:?}", e);
                    e
                })?;
            #[cfg(target_arch = "loongarch64")]
            axhal::arch::flush_icache_all();
            continue;
        }

        // Writable segment / RO-with-bss / no cache: private copy. Pages are
        // zero-allocated, then the file portion is read from the cache and
        // written in (the bss tail stays zero).
        uspace
            .map_alloc(
                seg_start,
                seg_align_size,
                segement.flags,
                true,
                PageSize::Size4K,
            )
            .map_err(|e| {
                error!("[map_elf] map_alloc failed: {:?}", e);
                e
            })?;
        if segement.filesz > 0 {
            let mut data: Vec<u8> = vec![0u8; segement.filesz as usize];
              reader(segement.offset as u64, &mut data);
            uspace.write(segement.vaddr, PageSize::Size4K, &data)?;
        }
        #[cfg(target_arch = "loongarch64")]
        axhal::arch::flush_icache_all();
    }
    Ok(elf_parser)
}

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
    log_build_script_exec_probe(path);

    // Obtain (or create) the page cache for this binary, then read just enough
    // of the file (header + program headers) to parse the ELF. The bulk of the
    // binary is NOT read here — read-only segments are demand-paged from the
    // cache in `map_elf`, and data/TLS portions are read lazily via the cache.
    trace!("[LUA] begin load '{}'", path);
      let use_file_cache = !is_mutable_cargo_target_path(path);
      let cache = if use_file_cache {
          Some(crate::page_cache::get_or_create_file_cache(path)?)
      } else {
          None
      };
      let cache_pages_before = cache.as_ref().map(|c| c.resident_pages()).unwrap_or(0);
      let direct_reader = if cache.is_none() {
          Some(build_direct_file_reader(path)?)
      } else {
          None
      };
      let reader: FileReadFn = if let Some(ref cache) = cache {
          let cache = cache.clone();
          Arc::new(move |offset, buf| cache.read_bytes(offset, buf))
      } else {
          direct_reader.as_ref().unwrap().clone()
      };
      let file_size = cache
          .as_ref()
          .map(|c| c.size)
          .unwrap_or_else(|| {
              let fs = FS_CONTEXT.lock();
              fs.resolve(path)
                  .ok()
                  .and_then(|loc| loc.metadata().ok())
                  .map(|m| m.size)
                  .unwrap_or(0)
          });
      let hdr_len = (file_size as usize).min(65536);
    let mut header_buf: Vec<u8> = vec![0u8; hdr_len];
      reader(0, &mut header_buf);
    trace!(
        "[LUA] '{}' size={} hdr_len={} magic={:02x?}",
        path,
          file_size,
        hdr_len,
        &header_buf[..4.min(header_buf.len())]
    );

    // Shebang script: re-dispatch via the interpreter line before any
    // extension-based fallback so `#!/usr/bin/env bash` works correctly.
    if header_buf.starts_with(b"#!") {
        let head = &header_buf[2..header_buf.len().min(256)];
        let pos = head.iter().position(|c| *c == b'\n').unwrap_or(head.len());
        let line = core::str::from_utf8(&head[..pos]).map_err(|_| AxError::InvalidData)?;
        let mut new_args: Vec<String> = line
            .trim()
            .splitn(2, |c: char| c.is_ascii_whitespace())
            .map(|s| s.trim_ascii().to_owned())
            .collect();
        // interpreter  script-path  original-args[1..]
        new_args.push(path.to_owned());
        new_args.extend(args.iter().skip(1).cloned());
        return load_user_app(uspace, None, &new_args, envs);
    }

    // Legacy fallback for scripts without a shebang.
    if path.ends_with(".sh") {
        let new_args: Vec<String> = core::iter::once("/bin/sh".to_owned())
            .chain(args.iter().cloned())
            .collect();
        return load_user_app(uspace, None, &new_args, envs);
    }

    let elf = ElfFile::new(&header_buf).map_err(|e| {
        warn!("[LUA] '{}' ELF parse FAILED: {:?}", path, e);
        LinuxError::ENOEXEC
    })?;
    trace!("[LUA] '{}' ELF header parsed OK", path);

    let ldso_entry_and_base = if let Some(header) = elf
        .program_iter()
        .find(|ph| ph.get_type() == Ok(xmas_elf::program::Type::Interp))
    {
        let ldso = match header.get_data(&elf) {
            Ok(SegmentData::Undefined(data)) => data,
            _ => panic!("Invalid data in Interp Elf Program Header"),
        };
        let ldso = CStr::from_bytes_with_nul(ldso)
            .ok()
            .and_then(|it| it.to_str().ok())
            .ok_or(LinuxError::EINVAL)?;
        trace!("[LUA] '{}' has interp ld.so = '{}'", path, ldso);

        // ld.so gets its own page cache (its own file identity) and is parsed
        // from its own header region, exactly like the main binary.
        let ldso_cache = crate::page_cache::get_or_create_file_cache(ldso)?;
          let ldso_reader: FileReadFn = {
              let cache = ldso_cache.clone();
              Arc::new(move |offset, buf| cache.read_bytes(offset, buf))
          };
        let ldso_pages_before = ldso_cache.resident_pages();
        let lhdr_len = (ldso_cache.size as usize).min(65536);
        let mut ldso_hdr: Vec<u8> = vec![0u8; lhdr_len];
          ldso_reader(0, &mut ldso_hdr);
        let ldso_elf = ElfFile::new(&ldso_hdr).map_err(|_| LinuxError::ENOEXEC)?;
        let ldso_parser =
              map_elf(
                  uspace,
                  starry_config::USER_INTERP_BASE,
                  &ldso_elf,
                  Some(&ldso_cache),
                  &ldso_reader,
              )?;
        Some((ldso_parser.entry(), ldso_parser.base()))
    } else {
        None
    };

      let elf_parser = map_elf(uspace, uspace.base().as_usize(), &elf, cache.as_ref(), &reader)?;
    let entry = ldso_entry_and_base
        .map(|it| it.0)
        .unwrap_or_else(|| elf_parser.entry());
    debug!("[LUA] '{}' mapped entry={:#x} {}",
        path, entry,
          if cache.is_some() && cache_pages_before == 0 {
              "COLD(from disk)"
          } else if cache.is_some() {
              "WARM(pagecache)"
          } else {
              "DIRECT(file)"
          });
    let auxv = elf_parser
        .aux_vector(PAGE_SIZE_4K, ldso_entry_and_base.map(|it| it.1))
        .collect::<Vec<_>>();

        // TLS — 为用户程序布置静态 TLS，并设置初始 tp。
        // RISC-V / LoongArch glibc 还会在 tp 之前访问 pre-TCB / TCB /
        // pthread descriptor；只映射 PT_TLS 本体会让静态 glibc 程序一
        // 进入用户态就写到低地址并崩溃。
    debug!("[TLS] setting up TLS for '{}'", path);
    let tp = elf.program_iter()
        .find(|ph| ph.get_type() == Ok(xmas_elf::program::Type::Tls))
        .map(|ph| {
              let memsz = ph.mem_size() as usize;
            let filesz = ph.file_size() as usize;
              let align = ph.align() as usize;
              let align = align.max(16);
              let pre_space = user_tls_pre_space();
              let tcbhead_size = user_tls_tcbhead_size();
              let dtv_size = user_tls_dtv_size();
              let tls_offset = memory_addr::align_up(pre_space, align);
              let total_size = memory_addr::align_up(tls_offset + memsz, PAGE_SIZE_4K);
            if memsz == 0 {
                return 0;
            }
            let tls_start = uspace
                .find_free_area(
                    uspace.base(),
                      total_size,
                    VirtAddrRange::new(uspace.base(), uspace.end()),
                    PageSize::Size4K,
                )
                .map(|addr| {
                      let tp_addr = addr + pre_space;
                      let tls_data_addr = addr + tls_offset;
                    let _ = uspace.map_alloc(
                          addr, total_size,
                        MappingFlags::READ | MappingFlags::WRITE | MappingFlags::USER,
                        true, PageSize::Size4K,
                    );
                    if filesz > 0 {
                          // Read the TLS initial image from the selected reader
                          // so mutable cargo outputs can bypass FilePageCache.
                        let mut data: Vec<u8> = vec![0u8; filesz];
                          reader(ph.offset() as u64, &mut data);
                          let _ = uspace.write(tls_data_addr, PageSize::Size4K, &data);
                      }
                      if tcbhead_size != 0 && dtv_size != 0 && pre_space >= tcbhead_size + dtv_size {
                          let dtv_minus_one = tp_addr - tcbhead_size - dtv_size;
                          let dtv = dtv_minus_one + 16usize;
                          let dtv_slots = 2usize.to_ne_bytes();
                          let dtv_generation = 1usize.to_ne_bytes();
                          let mut dtv_module1 = [0u8; 16];
                          dtv_module1[..8]
                              .copy_from_slice(&tls_data_addr.as_usize().to_ne_bytes());
                          let _ = uspace.write(dtv_minus_one, PageSize::Size4K, &dtv_slots);
                          let _ = uspace.write(dtv, PageSize::Size4K, &dtv_generation);
                          let _ = uspace.write(dtv + 16usize, PageSize::Size4K, &dtv_module1);
                          let mut tcbhead = [0u8; 16];
                          tcbhead[..8].copy_from_slice(&dtv.as_usize().to_ne_bytes());
                          let _ = uspace.write(tp_addr - tcbhead_size, PageSize::Size4K, &tcbhead);
                    }
                      tp_addr.as_usize()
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
        false,  // 恢复惰性分配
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
