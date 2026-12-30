use std::ops::{Deref, DerefMut};
use std::time::Duration;

pub const SLAB_ALIGNMENT: usize = 64 * 1024;
pub const SLAB_CAPACITY: usize = 256 * 1024;
pub const SSH_SFTP_HEADER_RESERVE: usize = 128; // 128B headroom so handles up to 100B never underflow!
pub const AEAD_TAG_AND_PAD_RESERVE: usize = 128;

#[cfg(target_os = "windows")]
extern "system" {
    fn VirtualAlloc(
        lpAddress: *mut std::ffi::c_void,
        dwSize: usize,
        flAllocationType: u32,
        flProtect: u32,
    ) -> *mut std::ffi::c_void;

    fn VirtualFree(
        lpAddress: *mut std::ffi::c_void,
        dwSize: usize,
        dwFreeType: u32,
    ) -> i32;
}

#[cfg(target_os = "windows")]
const MEM_COMMIT: u32 = 0x00001000;
#[cfg(target_os = "windows")]
const MEM_RESERVE: u32 = 0x00002000;
#[cfg(target_os = "windows")]
const PAGE_READWRITE: u32 = 0x04;
#[cfg(target_os = "windows")]
const MEM_RELEASE: u32 = 0x00008000;

#[cfg(not(target_os = "windows"))]
extern "C" {
    fn posix_memalign(
        memptr: *mut *mut std::ffi::c_void,
        alignment: usize,
        size: usize,
    ) -> std::ffi::c_int;
    fn free(ptr: *mut std::ffi::c_void);
}

pub struct PageAlignedBuffer {
    ptr: *mut u8,
    capacity: usize,
}

unsafe impl Send for PageAlignedBuffer {}
unsafe impl Sync for PageAlignedBuffer {}

impl PageAlignedBuffer {
    pub fn new() -> Result<Self, String> {
        Self::with_capacity(SLAB_CAPACITY)
    }

    pub fn with_capacity(capacity: usize) -> Result<Self, String> {
        let rounded_cap = capacity.div_ceil(SLAB_ALIGNMENT) * SLAB_ALIGNMENT;

        #[cfg(target_os = "windows")]
        let raw_ptr = unsafe {
            VirtualAlloc(
                std::ptr::null_mut(),
                rounded_cap,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            ) as *mut u8
        };

        #[cfg(not(target_os = "windows"))]
        let raw_ptr = unsafe {
            let mut memptr: *mut std::ffi::c_void = std::ptr::null_mut();
            let ret = posix_memalign(&mut memptr, SLAB_ALIGNMENT, rounded_cap);
            if ret != 0 {
                return Err(format!("posix_memalign failed with code {ret}"));
            }
            memptr as *mut u8
        };

        if raw_ptr.is_null() {
            return Err("Failed to allocate page-aligned virtual memory buffer".into());
        }

        assert_eq!(
            (raw_ptr as usize) % SLAB_ALIGNMENT,
            0,
            "Virtual memory allocation must be 64 KiB aligned"
        );

        Ok(Self {
            ptr: raw_ptr,
            capacity: rounded_cap,
        })
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.capacity) }
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.capacity) }
    }

    #[inline]
    pub fn as_ptr(&self) -> *const u8 {
        self.ptr
    }

    #[inline]
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr
    }

    /// Returns a mutable slice to the payload region reserved at offset `SSH_SFTP_HEADER_RESERVE`.
    pub fn payload_window_mut(&mut self, max_payload_len: usize) -> &mut [u8] {
        let max_avail = self
            .capacity
            .saturating_sub(SSH_SFTP_HEADER_RESERVE + AEAD_TAG_AND_PAD_RESERVE);
        let len = max_payload_len.min(max_avail);
        let slice = self.as_mut_slice();
        &mut slice[SSH_SFTP_HEADER_RESERVE..SSH_SFTP_HEADER_RESERVE + len]
    }

    /// Formats an `SSH_FXP_WRITE` request in-place directly in front of the payload at offset
    /// `SSH_SFTP_HEADER_RESERVE`, avoiding any buffer copying or intermediate allocations.
    ///
    /// The formatted SFTP packet structure:
    /// - `[start .. start + 4]`: 4-byte packet length (`21 + handle.len() + payload_len`)
    /// - `[start + 4]`: 1-byte packet type `SSH_FXP_WRITE` (6)
    /// - `[start + 5 .. start + 9]`: 4-byte `request_id` (big-endian)
    /// - `[start + 9 .. start + 13]`: 4-byte handle length (big-endian)
    /// - `[start + 13 .. start + 13 + handle.len()]`: handle bytes
    /// - `[.. + 8]`: 8-byte file offset (big-endian)
    /// - `[.. + 4]`: 4-byte payload length (big-endian)
    /// - Followed immediately by payload at `SSH_SFTP_HEADER_RESERVE .. SSH_SFTP_HEADER_RESERVE + payload_len`.
    pub fn frame_sftp_write_in_place(
        &mut self,
        request_id: u32,
        handle: &[u8],
        offset: u64,
        payload_len: usize,
    ) -> &[u8] {
        let header_len = 25 + handle.len();
        assert!(
            header_len <= SSH_SFTP_HEADER_RESERVE,
            "SFTP handle too large ({} bytes) for header reserve ({})",
            handle.len(),
            SSH_SFTP_HEADER_RESERVE
        );

        let start = SSH_SFTP_HEADER_RESERVE - header_len;
        let packet_payload_len = (21 + handle.len() + payload_len) as u32;

        let slice = self.as_mut_slice();
        slice[start..start + 4].copy_from_slice(&packet_payload_len.to_be_bytes());
        slice[start + 4] = 6; // SSH_FXP_WRITE
        slice[start + 5..start + 9].copy_from_slice(&request_id.to_be_bytes());
        slice[start + 9..start + 13].copy_from_slice(&(handle.len() as u32).to_be_bytes());
        slice[start + 13..start + 13 + handle.len()].copy_from_slice(handle);

        let off_idx = start + 13 + handle.len();
        slice[off_idx..off_idx + 8].copy_from_slice(&offset.to_be_bytes());

        let data_len_idx = off_idx + 8;
        slice[data_len_idx..data_len_idx + 4].copy_from_slice(&(payload_len as u32).to_be_bytes());

        let total_end = SSH_SFTP_HEADER_RESERVE + payload_len;
        &self.as_slice()[start..total_end]
    }
}

impl Drop for PageAlignedBuffer {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            #[cfg(target_os = "windows")]
            unsafe {
                VirtualFree(self.ptr as *mut std::ffi::c_void, 0, MEM_RELEASE);
            }
            #[cfg(not(target_os = "windows"))]
            unsafe {
                free(self.ptr as *mut std::ffi::c_void);
            }
            self.ptr = std::ptr::null_mut();
        }
    }
}

pub struct SlabGuard {
    slab: Option<PageAlignedBuffer>,
    sender: crossbeam_channel::Sender<PageAlignedBuffer>,
}

impl Deref for SlabGuard {
    type Target = PageAlignedBuffer;
    fn deref(&self) -> &Self::Target {
        self.slab.as_ref().expect("SlabGuard slab present")
    }
}

impl DerefMut for SlabGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.slab.as_mut().expect("SlabGuard slab present")
    }
}

impl Drop for SlabGuard {
    fn drop(&mut self) {
        if let Some(slab) = self.slab.take() {
            let _ = self.sender.try_send(slab);
        }
    }
}

#[derive(Clone)]
pub struct AlignedSlabPool {
    pool: crossbeam_channel::Receiver<PageAlignedBuffer>,
    sender: crossbeam_channel::Sender<PageAlignedBuffer>,
}

impl AlignedSlabPool {
    pub fn new(capacity: usize) -> Result<Self, String> {
        let (sender, pool) = crossbeam_channel::bounded(capacity.max(1));
        for _ in 0..capacity {
            let slab = PageAlignedBuffer::new()?;
            let _ = sender.send(slab);
        }
        Ok(Self { pool, sender })
    }

    pub fn checkout(&self) -> SlabGuard {
        let slab = self
            .pool
            .try_recv()
            .unwrap_or_else(|_| PageAlignedBuffer::new().expect("Allocate fallback slab"));
        SlabGuard {
            slab: Some(slab),
            sender: self.sender.clone(),
        }
    }

    pub fn checkout_timeout(&self, timeout: Duration) -> Result<SlabGuard, String> {
        match self.pool.recv_timeout(timeout) {
            Ok(slab) => Ok(SlabGuard {
                slab: Some(slab),
                sender: self.sender.clone(),
            }),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                let slab = PageAlignedBuffer::new()?;
                Ok(SlabGuard {
                    slab: Some(slab),
                    sender: self.sender.clone(),
                })
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                Err("AlignedSlabPool disconnected".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_page_aligned_buffer_allocation_and_alignment() {
        let buffer = PageAlignedBuffer::new().expect("VirtualAlloc must succeed");
        assert_eq!(buffer.capacity(), SLAB_CAPACITY);
        assert_eq!(
            (buffer.as_ptr() as usize) % SLAB_ALIGNMENT,
            0,
            "Buffer pointer must be 64 KiB aligned"
        );
    }

    #[test]
    fn test_frame_sftp_write_in_place_packet_structure() {
        let mut buffer = PageAlignedBuffer::new().expect("Allocation failed");
        let handle = b"handle-xyz-123";
        let offset = 1048576u64;
        let test_payload = b"Hello, Next-Gen Zero-Copy SFTP!";

        {
            let window = buffer.payload_window_mut(test_payload.len());
            window.copy_from_slice(test_payload);
        }

        let framed = buffer.frame_sftp_write_in_place(42, handle, offset, test_payload.len());

        let expected_header_len = 25 + handle.len();
        let expected_total_len = expected_header_len + test_payload.len();
        assert_eq!(framed.len(), expected_total_len);

        let packet_len = u32::from_be_bytes(framed[0..4].try_into().unwrap());
        assert_eq!(packet_len as usize, 21 + handle.len() + test_payload.len());

        assert_eq!(framed[4], 6); // SSH_FXP_WRITE
        let req_id = u32::from_be_bytes(framed[5..9].try_into().unwrap());
        assert_eq!(req_id, 42);

        let h_len = u32::from_be_bytes(framed[9..13].try_into().unwrap()) as usize;
        assert_eq!(h_len, handle.len());
        assert_eq!(&framed[13..13 + h_len], handle);

        let off = u64::from_be_bytes(framed[13 + h_len..21 + h_len].try_into().unwrap());
        assert_eq!(off, offset);

        let data_len = u32::from_be_bytes(framed[21 + h_len..25 + h_len].try_into().unwrap()) as usize;
        assert_eq!(data_len, test_payload.len());

        assert_eq!(&framed[25 + h_len..], test_payload);
    }

    #[test]
    fn test_aligned_slab_pool_checkout_and_recycle() {
        let pool = AlignedSlabPool::new(2).expect("Pool creation failed");
        let g1 = pool.checkout();
        let g2 = pool.checkout();
        assert_eq!(g1.capacity(), SLAB_CAPACITY);
        assert_eq!(g2.capacity(), SLAB_CAPACITY);

        let ptr1 = g1.as_ptr();
        drop(g1);

        let g3 = pool.checkout();
        assert_eq!(g3.as_ptr(), ptr1, "Recycled slab should reuse same buffer");
    }
}
