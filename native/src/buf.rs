//! Minimal malloc-backed growable byte buffer and `(dev, ino)` hash set.

use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;

use crate::sys::{free, malloc, realloc};

pub(crate) struct ByteBuf {
    pub(crate) pointer: *mut u8,
    pub(crate) length: usize,
    capacity: usize,
}

impl ByteBuf {
    pub(crate) fn new(capacity: usize) -> Option<Self> {
        let pointer = if capacity == 0 {
            ptr::null_mut()
        } else {
            let allocated_pointer = unsafe { malloc(capacity).cast::<u8>() };
            if allocated_pointer.is_null() {
                return None;
            }
            allocated_pointer
        };
        Some(Self {
            pointer,
            length: 0,
            capacity,
        })
    }

    fn reserve(&mut self, additional: usize) -> bool {
        let Some(required_length) = self.length.checked_add(additional) else {
            return false;
        };
        if required_length <= self.capacity {
            return true;
        }
        let mut new_capacity = if self.capacity == 0 {
            256
        } else {
            self.capacity
        };
        while new_capacity < required_length {
            match new_capacity.checked_mul(2) {
                Some(doubled_capacity) => new_capacity = doubled_capacity,
                None => return false,
            }
        }
        let new_pointer =
            unsafe { realloc(self.pointer.cast::<c_void>(), new_capacity).cast::<u8>() };
        if new_pointer.is_null() {
            return false;
        }
        self.pointer = new_pointer;
        self.capacity = new_capacity;
        true
    }

    pub(crate) fn push_bytes(&mut self, data: &[u8]) -> bool {
        if !self.reserve(data.len()) {
            return false;
        }
        if !data.is_empty() {
            unsafe {
                ptr::copy_nonoverlapping(data.as_ptr(), self.pointer.add(self.length), data.len());
            }
            self.length += data.len();
        }
        true
    }

    pub(crate) fn push(&mut self, byte: u8) -> bool {
        if !self.reserve(1) {
            return false;
        }
        unsafe {
            *self.pointer.add(self.length) = byte;
        }
        self.length += 1;
        true
    }

    #[inline]
    pub(crate) fn truncate(&mut self, new_length: usize) {
        if new_length < self.length {
            self.length = new_length;
        }
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[u8] {
        if self.length == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(self.pointer, self.length) }
        }
    }

    #[inline]
    pub(crate) fn as_cstr(&mut self) -> Option<*const c_char> {
        if !self.reserve(1) {
            return None;
        }
        unsafe {
            *self.pointer.add(self.length) = 0;
        }
        Some(self.pointer.cast::<c_char>())
    }
}

impl Drop for ByteBuf {
    fn drop(&mut self) {
        if !self.pointer.is_null() {
            unsafe { free(self.pointer.cast::<c_void>()) };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InsertOutcome {
    Inserted,
    AlreadyPresent,
    OutOfMemory,
}

#[derive(Clone, Copy)]
struct DevInoSlot {
    device: u64,
    inode: u64,
    used: bool,
}

pub(crate) struct DevInoSet {
    slots: *mut DevInoSlot,
    capacity: usize,
    length: usize,
}

impl DevInoSet {
    pub(crate) fn new() -> Self {
        Self {
            slots: ptr::null_mut(),
            capacity: 0,
            length: 0,
        }
    }

    #[inline]
    fn hash(device: u64, inode: u64) -> usize {
        let mut mixed_hash = device.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ inode;
        mixed_hash ^= mixed_hash >> 30;
        mixed_hash = mixed_hash.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed_hash ^= mixed_hash >> 27;
        mixed_hash = mixed_hash.wrapping_mul(0x94D0_49BB_1331_11EB);
        (mixed_hash ^ (mixed_hash >> 31)) as usize
    }

    fn grow(&mut self, new_capacity: usize) -> bool {
        let Some(allocation_bytes) = new_capacity.checked_mul(core::mem::size_of::<DevInoSlot>())
        else {
            return false;
        };
        let new_slots = unsafe { malloc(allocation_bytes).cast::<DevInoSlot>() };
        if new_slots.is_null() {
            return false;
        }
        for i in 0..new_capacity {
            unsafe {
                new_slots.add(i).write(DevInoSlot {
                    device: 0,
                    inode: 0,
                    used: false,
                });
            }
        }
        let mask = new_capacity - 1;
        if !self.slots.is_null() {
            for i in 0..self.capacity {
                let slot = unsafe { *self.slots.add(i) };
                if slot.used {
                    let mut slot_index = Self::hash(slot.device, slot.inode) & mask;
                    loop {
                        let destination_slot = unsafe { &mut *new_slots.add(slot_index) };
                        if !destination_slot.used {
                            *destination_slot = slot;
                            break;
                        }
                        slot_index = (slot_index + 1) & mask;
                    }
                }
            }
            unsafe { free(self.slots.cast::<c_void>()) };
        }
        self.slots = new_slots;
        self.capacity = new_capacity;
        true
    }

    /// Insert `(device, inode)`, distinguishing newly inserted entries, duplicates, and OOM.
    #[inline]
    pub(crate) fn insert(&mut self, device: u64, inode: u64) -> InsertOutcome {
        self.insert_with_max_capacity(device, inode, usize::MAX)
    }

    fn insert_with_max_capacity(
        &mut self,
        device: u64,
        inode: u64,
        max_capacity: usize,
    ) -> InsertOutcome {
        if self.capacity > 0 {
            let mask = self.capacity - 1;
            let mut slot_index = Self::hash(device, inode) & mask;
            loop {
                let slot = unsafe { &mut *self.slots.add(slot_index) };
                if !slot.used {
                    if self.length < self.capacity / 2 {
                        slot.device = device;
                        slot.inode = inode;
                        slot.used = true;
                        self.length += 1;
                        return InsertOutcome::Inserted;
                    }
                    break;
                }
                if slot.device == device && slot.inode == inode {
                    return InsertOutcome::AlreadyPresent;
                }
                slot_index = (slot_index + 1) & mask;
            }
        }

        let next_capacity = if self.capacity == 0 {
            64
        } else {
            match self.capacity.checked_mul(2) {
                Some(doubled_capacity) => doubled_capacity,
                None => return InsertOutcome::OutOfMemory,
            }
        };
        if next_capacity > max_capacity || !self.grow(next_capacity) {
            return InsertOutcome::OutOfMemory;
        }

        let mask = self.capacity - 1;
        let mut slot_index = Self::hash(device, inode) & mask;
        loop {
            let slot = unsafe { &mut *self.slots.add(slot_index) };
            if !slot.used {
                slot.device = device;
                slot.inode = inode;
                slot.used = true;
                self.length += 1;
                return InsertOutcome::Inserted;
            }
            slot_index = (slot_index + 1) & mask;
        }
    }
}

impl Drop for DevInoSet {
    fn drop(&mut self) {
        if !self.slots.is_null() {
            unsafe { free(self.slots.cast::<c_void>()) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_ino_set_tracks_duplicates_across_rehashes() {
        let mut visited = DevInoSet::new();
        for index in 0..200u64 {
            assert_eq!(visited.insert(7, index * 13 + 1), InsertOutcome::Inserted);
        }
        assert_eq!(visited.length, 200);
        assert!(visited.capacity >= 512);
        for index in 0..200u64 {
            assert_eq!(
                visited.insert(7, index * 13 + 1),
                InsertOutcome::AlreadyPresent
            );
        }
        assert_eq!(visited.length, 200);
    }

    #[test]
    fn dev_ino_set_distinguishes_oom_from_already_present() {
        let mut empty_capped = DevInoSet::new();
        assert_eq!(
            empty_capped.insert_with_max_capacity(1, 1, 0),
            InsertOutcome::OutOfMemory
        );
        assert_eq!(empty_capped.capacity, 0);
        assert_eq!(empty_capped.length, 0);

        let mut single_table = DevInoSet::new();
        for inode in 0..32u64 {
            assert_eq!(
                single_table.insert_with_max_capacity(42, inode, 64),
                InsertOutcome::Inserted
            );
        }
        assert_eq!(single_table.capacity, 64);
        assert_eq!(single_table.length, 32);

        // At the exact 50% load grow threshold, duplicates still report AlreadyPresent without growing.
        for inode in 0..32u64 {
            assert_eq!(
                single_table.insert_with_max_capacity(42, inode, 64),
                InsertOutcome::AlreadyPresent
            );
        }

        // A genuinely new entry that requires growing past max_capacity reports OutOfMemory
        // (never masquerading as AlreadyPresent) and leaves existing entries intact.
        assert_eq!(
            single_table.insert_with_max_capacity(42, 999, 64),
            InsertOutcome::OutOfMemory
        );
        assert_eq!(single_table.length, 32);
        assert!(!single_table.grow(usize::MAX));
        assert_eq!(
            single_table.insert_with_max_capacity(42, 0, 64),
            InsertOutcome::AlreadyPresent
        );
    }
}
