//! Port of `core/vm/stack.go`.

use quorum_common::U256;

/// Maximum stack size (`params.StackLimit`).
pub const STACK_LIMIT: usize = 1024;

/// Stack is an object for basic stack operations. Items popped to the stack are
/// expected to be changed and modified. The limit (1024) is checked by the interpreter
/// through the per-operation `min_stack`/`max_stack` values before an operation runs.
#[derive(Debug)]
pub struct Stack {
    data: Vec<U256>,
}

impl Default for Stack {
    fn default() -> Self {
        Self::new()
    }
}

impl Stack {
    /// A stack with the full 1024 slots reserved, so the interpreter never reallocates.
    pub fn new() -> Self {
        Stack { data: Vec::with_capacity(STACK_LIMIT + 1) }
    }

    /// Resets the stack for reuse from a pool.
    pub fn reset(&mut self) {
        self.data.clear();
    }

    /// Data returns the underlying items (bottom first).
    #[inline]
    pub fn data(&self) -> &[U256] {
        &self.data
    }

    #[inline(always)]
    pub fn push(&mut self, d: U256) {
        // NOTE push limit (1024) is checked by the interpreter
        self.data.push(d);
    }

    #[inline(always)]
    pub fn pop(&mut self) -> U256 {
        self.data.pop().expect("stack underflow")
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.data.len()
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    #[inline(always)]
    pub fn swap(&mut self, n: usize) {
        let l = self.data.len();
        self.data.swap(l - n, l - 1);
    }

    #[inline(always)]
    pub fn dup(&mut self, n: usize) {
        let v = self.data[self.data.len() - n];
        self.data.push(v);
    }

    #[inline(always)]
    pub fn peek(&mut self) -> &mut U256 {
        let l = self.data.len();
        &mut self.data[l - 1]
    }

    /// Back returns the n'th item in stack (0 is the top).
    #[inline(always)]
    pub fn back(&self, n: usize) -> &U256 {
        &self.data[self.data.len() - n - 1]
    }

    /// Mutable `Back`.
    #[inline(always)]
    pub fn back_mut(&mut self, n: usize) -> &mut U256 {
        let l = self.data.len();
        &mut self.data[l - n - 1]
    }
}
