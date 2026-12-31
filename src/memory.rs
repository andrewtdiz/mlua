use std::alloc::{self, Layout};
use std::os::raw::c_void;
use std::ptr;

pub(crate) static ALLOCATOR: ffi::lua_Alloc = allocator;

#[repr(C)]
#[derive(Default)]
pub(crate) struct MemoryState {
    used_memory: isize,
    memory_limit: isize,
    // Can be set to temporary ignore the memory limit.
    // This is used when calling `lua_pushcfunction` for lua5.1/jit/luau.
    ignore_limit: bool,
    #[cfg(feature = "luau")]
    allocation_failed: bool,
    #[cfg(feature = "luau")]
    report_alloc_failure: bool,
    #[cfg(feature = "luau")]
    failed_allocation_size: Option<usize>,
}

impl MemoryState {
    #[cold]
    fn reject(&mut self, size: usize) -> *mut c_void {
        #[cfg(feature = "luau")]
        {
            self.allocation_failed = true;
            self.failed_allocation_size.get_or_insert(size);
        }
        #[cfg(not(feature = "luau"))]
        let _ = size;
        ptr::null_mut()
    }

    #[cfg(feature = "luau")]
    pub(crate) fn take_failed_allocation_size(&mut self) -> Option<usize> {
        self.failed_allocation_size.take()
    }

    #[cfg(feature = "luau")]
    #[inline]
    pub(crate) unsafe fn get(state: *mut ffi::lua_State) -> *mut Self {
        let mut mem_state = ptr::null_mut();
        ffi::lua_getallocf(state, &mut mem_state);
        mlua_assert!(!mem_state.is_null(), "Luau state has no allocator userdata");
        mem_state as *mut MemoryState
    }

    #[cfg(not(feature = "luau"))]
    #[inline]
    pub(crate) unsafe fn get(state: *mut ffi::lua_State) -> *mut Self {
        let mut mem_state = ptr::null_mut();
        if !ptr::fn_addr_eq(ffi::lua_getallocf(state, &mut mem_state), ALLOCATOR) {
            mem_state = ptr::null_mut();
        }
        mem_state as *mut MemoryState
    }

    #[inline]
    pub(crate) fn used_memory(&self) -> usize {
        self.used_memory as usize
    }

    #[inline]
    pub(crate) fn memory_limit(&self) -> usize {
        self.memory_limit as usize
    }

    #[inline]
    pub(crate) fn set_memory_limit(&mut self, limit: usize) -> usize {
        #[cfg(feature = "luau")]
        {
            self.report_alloc_failure = true;
        }
        let prev_limit = self.memory_limit;
        self.memory_limit = limit.min(isize::MAX as usize) as isize;
        prev_limit as usize
    }

    // This function is used primarily for calling `lua_pushcfunction` in lua5.1/jit/luau
    // to bypass the memory limit (if set).
    #[cfg(any(feature = "lua51", feature = "luajit", feature = "luau"))]
    #[inline]
    pub(crate) unsafe fn relax_limit_with(state: *mut ffi::lua_State, f: impl FnOnce()) {
        let mem_state = Self::get(state);
        if !mem_state.is_null() {
            (*mem_state).ignore_limit = true;
            f();
            (*mem_state).ignore_limit = false;
        } else {
            f();
        }
    }

    // Does nothing apart from calling `f()`, we don't need to bypass any limits
    #[cfg(any(feature = "lua55", feature = "lua54", feature = "lua53", feature = "lua52"))]
    #[inline]
    pub(crate) unsafe fn relax_limit_with(_state: *mut ffi::lua_State, f: impl FnOnce()) {
        f();
    }

    #[cfg(feature = "luau")]
    #[inline]
    pub(crate) unsafe fn allocation_failed(state: *mut ffi::lua_State) -> bool {
        (*Self::get(state)).allocation_failed
    }
}

unsafe extern "C" fn allocator(
    extra: *mut c_void,
    ptr: *mut c_void,
    osize: usize,
    nsize: usize,
) -> *mut c_void {
    let mem_state = &mut *(extra as *mut MemoryState);
    #[cfg(feature = "luau")]
    {
        // Reset the flag
        mem_state.allocation_failed = false;
    }

    if nsize == 0 {
        // Free memory
        if !ptr.is_null() {
            let layout = Layout::from_size_align_unchecked(osize, ffi::SYS_MIN_ALIGN);
            alloc::dealloc(ptr as *mut u8, layout);
            mem_state.used_memory -= osize as isize;
        }
        return ptr::null_mut();
    }

    let Ok(new_layout) = Layout::from_size_align(nsize, ffi::SYS_MIN_ALIGN) else {
        return mem_state.reject(nsize);
    };
    let old_size = if ptr.is_null() { 0 } else { osize };
    let mem_diff = nsize as isize - old_size as isize;
    let mem_limit = mem_state.memory_limit;
    let Some(new_used_memory) = mem_state.used_memory.checked_add(mem_diff) else {
        return mem_state.reject(nsize);
    };
    if mem_diff > 0 && mem_limit > 0 && new_used_memory > mem_limit && !mem_state.ignore_limit {
        return mem_state.reject(nsize);
    }

    let new_ptr = if ptr.is_null() {
        alloc::alloc(new_layout)
    } else {
        let old_layout = Layout::from_size_align_unchecked(osize, ffi::SYS_MIN_ALIGN);
        alloc::realloc(ptr as *mut u8, old_layout, nsize)
    };
    if new_ptr.is_null() {
        #[cfg(feature = "luau")]
        if mem_state.report_alloc_failure && !mem_state.ignore_limit {
            return mem_state.reject(nsize);
        }
        alloc::handle_alloc_error(new_layout);
    }
    mem_state.used_memory = new_used_memory;
    new_ptr.cast()
}
