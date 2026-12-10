//! Exact port of Go's `container/heap` (the min-heap algorithms over a `len/less/swap`
//! interface). The sift order is observable (pop order among equal priorities, `setIndex`
//! call sequences), so `std::collections::BinaryHeap` must not be used in its place.

/// Go `heap.Interface` (with `sort.Interface` folded in). `push`/`pop` append to and remove
/// from the *end* of the underlying storage.
pub trait Interface {
    type Item;
    fn len(&self) -> usize;
    fn less(&self, i: usize, j: usize) -> bool;
    fn swap(&mut self, i: usize, j: usize);
    fn push(&mut self, x: Self::Item);
    fn pop(&mut self) -> Self::Item;
}

/// Go `heap.Init`.
pub fn init<H: Interface>(h: &mut H) {
    let n = h.len();
    let mut i = (n / 2) as isize - 1;
    while i >= 0 {
        down(h, i as usize, n);
        i -= 1;
    }
}

/// Go `heap.Push`.
pub fn push<H: Interface>(h: &mut H, x: H::Item) {
    h.push(x);
    let n = h.len();
    up(h, n - 1);
}

/// Go `heap.Pop`: removes and returns the minimum element. Panics if the heap is empty
/// (Go panics with an index error as well).
pub fn pop<H: Interface>(h: &mut H) -> H::Item {
    let n = h.len() - 1;
    h.swap(0, n);
    down(h, 0, n);
    h.pop()
}

/// Go `heap.Remove`: removes and returns the element at index `i`.
pub fn remove<H: Interface>(h: &mut H, i: usize) -> H::Item {
    let n = h.len() - 1;
    if n != i {
        h.swap(i, n);
        if !down(h, i, n) {
            up(h, i);
        }
    }
    h.pop()
}

/// Go `heap.Fix`: re-establishes the heap order after the element at `i` changed.
pub fn fix<H: Interface>(h: &mut H, i: usize) {
    let n = h.len();
    if !down(h, i, n) {
        up(h, i);
    }
}

fn up<H: Interface>(h: &mut H, mut j: usize) {
    loop {
        if j == 0 {
            break; // Go: i := (j-1)/2 == 0 == j
        }
        let i = (j - 1) / 2; // parent
        if i == j || !h.less(j, i) {
            break;
        }
        h.swap(i, j);
        j = i;
    }
}

fn down<H: Interface>(h: &mut H, i0: usize, n: usize) -> bool {
    let mut i = i0;
    loop {
        let j1 = 2 * i + 1;
        if j1 >= n {
            break;
        }
        let mut j = j1; // left child
        let j2 = j1 + 1;
        if j2 < n && h.less(j2, j1) {
            j = j2; // = 2*i + 2  // right child
        }
        if !h.less(j, i) {
            break;
        }
        h.swap(i, j);
        i = j;
    }
    i > i0
}

#[cfg(test)]
mod tests {
    use super::*;

    struct IntHeap(Vec<i32>);
    impl Interface for IntHeap {
        type Item = i32;
        fn len(&self) -> usize {
            self.0.len()
        }
        fn less(&self, i: usize, j: usize) -> bool {
            self.0[i] < self.0[j]
        }
        fn swap(&mut self, i: usize, j: usize) {
            self.0.swap(i, j)
        }
        fn push(&mut self, x: i32) {
            self.0.push(x)
        }
        fn pop(&mut self) -> i32 {
            self.0.pop().unwrap()
        }
    }

    // ported from container/heap example_intheap_test.go and heap_test.go
    #[test]
    fn int_heap_example() {
        let mut h = IntHeap(vec![2, 1, 5]);
        init(&mut h);
        push(&mut h, 3);
        assert_eq!(h.0[0], 1);
        let mut out = vec![];
        while h.len() > 0 {
            out.push(pop(&mut h));
        }
        assert_eq!(out, vec![1, 2, 3, 5]);
    }

    #[test]
    fn heap_test_remove_fix() {
        let mut h = IntHeap(vec![]);
        for i in (0..20).rev() {
            push(&mut h, i);
        }
        for i in 1..h.len() {
            assert!(!h.less(i, (i - 1) / 2), "heap invariant at {i}");
        }
        // remove arbitrary element
        let v = remove(&mut h, 7);
        let mut rest = vec![];
        while h.len() > 0 {
            rest.push(pop(&mut h));
        }
        let mut want: Vec<i32> = (0..20).filter(|x| *x != v).collect();
        want.sort();
        assert_eq!(rest, want);
        // fix after in-place change
        let mut h = IntHeap(vec![]);
        for i in [5, 3, 8, 1, 9, 2] {
            push(&mut h, i);
        }
        h.0[3] = 0;
        fix(&mut h, 3);
        assert_eq!(pop(&mut h), 0);
    }
}
