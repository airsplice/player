//! How the app takes memory from the system.
//!
//! Playing video takes and frees large blocks all the time: every decoded
//! and composed picture is megabytes, and each section of an H.264 stream
//! is decoded by a decoder made for it, with tens of megabytes of picture
//! buffers. On Linux, glibc first takes such blocks straight from the
//! system and gives them straight back, but after the first one is freed
//! it raises the size it treats that way (up to 32 MiB) and from then on
//! keeps them in its heaps. Each thread that allocates has a heap of its
//! own, the threads that decode come and go with every clip, and a heap
//! is only given back from its end: so one after another grows to hold a
//! decoder's worth and stays that size. The app then holds several times
//! the memory it is using, and more the longer it runs.

/// Blocks this size and larger come from the system and go back to it when
/// freed: glibc's own starting point, kept from rising.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const LARGE_BLOCK: libc::c_int = 128 << 10;

/// Have large blocks given back to the system as soon as they are freed.
/// Call it first thing, before any other thread allocates. It leaves a
/// threshold set in the environment (`MALLOC_MMAP_THRESHOLD_`) alone, and
/// does nothing where the allocator is not glibc's.
pub fn return_large_blocks() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if std::env::var_os("MALLOC_MMAP_THRESHOLD_").is_none() {
        // SAFETY: sets one of the allocator's options; it takes any value.
        unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, LARGE_BLOCK) };
    }
}

#[cfg(all(test, target_os = "linux", target_env = "gnu"))]
mod tests {
    /// Whether glibc took the block at `p` straight from the system: the
    /// flag it keeps for that, in the size just before the block.
    fn from_the_system(p: *const u8) -> bool {
        const IS_MMAPPED: usize = 2;
        // SAFETY: glibc keeps a block's size in the word before it.
        unsafe { p.cast::<usize>().sub(1).read() & IS_MMAPPED != 0 }
    }

    /// Set for the copy of the tests that runs this one alone.
    const ALONE: &str = "AIRSPLICE_TEST_MEMORY_ALONE";

    #[test]
    fn large_blocks_stay_out_of_the_heaps_after_one_is_freed() {
        // In a process of its own, as the app sets it first thing: here
        // other tests have filled the heaps already, and a heap with
        // room left is used whatever the size.
        if std::env::var_os(ALONE).is_none() {
            let name = "memory::tests::large_blocks_stay_out_of_the_heaps_after_one_is_freed";
            let alone = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", name]).env(ALONE, "1").env_remove("MALLOC_MMAP_THRESHOLD_").output().unwrap();
            assert!(alone.status.success(), "{}", String::from_utf8_lossy(&alone.stdout));
            return;
        }
        super::return_large_blocks();
        // A picture's worth, freed: left alone, glibc would now keep
        // every block up to that size in a heap.
        let picture = Vec::<u8>::with_capacity(8 << 20);
        assert!(from_the_system(picture.as_ptr()));
        drop(picture);
        for size in [4 << 20, 1 << 20, 256 << 10] {
            let block = Vec::<u8>::with_capacity(size);
            assert!(from_the_system(block.as_ptr()), "a {size} byte block went into a heap");
        }
        // Small blocks are still the heaps' business.
        assert!(!from_the_system(Vec::<u8>::with_capacity(4 << 10).as_ptr()));
    }
}
