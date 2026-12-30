/// Necrass accepts documents nested 500 levels and results nested 128 levels, and recurses through
/// both. A result level takes about 160 KiB without optimization, and under 10 KiB with it.
const SIZE: usize = if cfg!(debug_assertions) { 32 << 20 } else { 3 << 19 };

pub fn with_large_stack<T>(work: impl FnOnce() -> T) -> T {
    stacker::maybe_grow(SIZE, SIZE, work)
}
