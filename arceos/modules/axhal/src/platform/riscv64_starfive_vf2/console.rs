/// Writes a byte to the console via SBI.
///
/// On VF2, OpenSBI has already configured the DW APB UART,
/// so we can use the SBI console interface transparently.
pub fn putchar(c: u8) {
    sbi_rt::console_write_byte(c);
}

/// Writes bytes to the console from input u8 slice.
pub fn write_bytes(bytes: &[u8]) {
    use crate::mem::virt_to_phys;
    use memory_addr::VirtAddr;

    const MAX_RW_SIZE: usize = 256;

    let bytes = if cfg!(feature = "uspace")
        && (bytes.as_ptr() as usize) < axconfig::plat::PHYS_VIRT_OFFSET
    {
        &bytes.to_vec()
    } else {
        bytes
    };

    let mut write_len = 0;
    while write_len < bytes.len() {
        let len = sbi_rt::console_write(sbi_rt::Physical::new(
            (bytes.len() - write_len).min(MAX_RW_SIZE),
            virt_to_phys(VirtAddr::from_ptr_of(&bytes[write_len])).as_usize(),
            0,
        ))
        .value;
        if len == 0 {
            break;
        }
        write_len += len;
    }
}

/// Reads bytes from the console into the given mutable slice.
pub fn read_bytes(bytes: &mut [u8]) -> usize {
    use crate::mem::virt_to_phys;
    use memory_addr::VirtAddr;

    const MAX_RW_SIZE: usize = 256;

    let read_impl = |bytes: &mut [u8]| -> usize {
        sbi_rt::console_read(sbi_rt::Physical::new(
            bytes.len().min(MAX_RW_SIZE),
            virt_to_phys(VirtAddr::from_mut_ptr_of(bytes.as_mut_ptr())).as_usize(),
            0,
        ))
        .value
    };

    if cfg!(feature = "uspace") && (bytes.as_mut_ptr() as usize) < axconfig::plat::PHYS_VIRT_OFFSET
    {
        let mut temp = bytes.to_vec();
        let len = read_impl(&mut temp);
        bytes[..len].copy_from_slice(&temp[..len]);
        len
    } else {
        read_impl(bytes)
    }
}
