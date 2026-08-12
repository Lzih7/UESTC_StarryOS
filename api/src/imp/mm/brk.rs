use axerrno::LinuxResult;
use axhal::paging::{MappingFlags, PageSize};
use axtask::current;
use memory_addr::MemoryAddr;
use starry_core::task::StarryTaskExt;

pub fn sys_brk(addr: usize) -> LinuxResult<isize> {
    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    let process_data = ext.process_data();
    let heap_top = process_data.get_heap_top() as usize;
    let heap_bottom = process_data.get_heap_bottom() as usize;
    let heap_max = heap_bottom + starry_config::USER_HEAP_MAX;
    if addr != 0 && addr >= heap_bottom && addr <= heap_max {
        if addr > heap_top {
            let start = memory_addr::VirtAddr::from(heap_top).align_up_4k();
            let end = memory_addr::VirtAddr::from(addr).align_up_4k();
            if end > start {
                let result = process_data.aspace.lock().map_alloc(
                    start, end.as_usize() - start.as_usize(),
                    MappingFlags::READ | MappingFlags::WRITE | MappingFlags::USER,
                    false, PageSize::Size4K,
                );
                if result.is_err() {
                    // 映射失败时不推进 heap_top，避免后续访问到未映射地址。
                    return Ok(heap_top as isize);
                }
            }
        }
        process_data.set_heap_top(addr);
        return Ok(addr as isize);
    }
    Ok(heap_top as isize)
}
