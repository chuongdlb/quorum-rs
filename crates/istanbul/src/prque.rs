//! Port of `gopkg.in/karalabe/cookiejar.v2/collections/prque` (the priority queue the IBFT and
//! QBFT cores use for the backlog and the pending requests): a max-priority queue over
//! `float32` priorities built on `container/heap`'s binary heap, so that items with equal
//! priority pop in exactly the order Go's implementation yields them.

struct Item<T> {
    value: T,
    priority: f32,
}

/// Go `prque.Prque`.
pub struct Prque<T> {
    items: Vec<Item<T>>,
}

impl<T> Default for Prque<T> {
    fn default() -> Self {
        Prque { items: Vec::new() }
    }
}

impl<T> Prque<T> {
    /// Go `New`.
    pub fn new() -> Prque<T> {
        Prque::default()
    }

    fn less(&self, i: usize, j: usize) -> bool {
        self.items[i].priority > self.items[j].priority
    }

    /// `container/heap.up`.
    fn up(&mut self, mut j: usize) {
        loop {
            if j == 0 {
                break;
            }
            let i = (j - 1) / 2;
            if i == j || !self.less(j, i) {
                break;
            }
            self.items.swap(i, j);
            j = i;
        }
    }

    /// `container/heap.down`.
    fn down(&mut self, i0: usize, n: usize) -> bool {
        let mut i = i0;
        loop {
            let j1 = 2 * i + 1;
            if j1 >= n {
                break;
            }
            let mut j = j1;
            let j2 = j1 + 1;
            if j2 < n && self.less(j2, j1) {
                j = j2;
            }
            if !self.less(j, i) {
                break;
            }
            self.items.swap(i, j);
            i = j;
        }
        i > i0
    }

    /// Go `Push`.
    pub fn push(&mut self, data: T, priority: f32) {
        self.items.push(Item { value: data, priority });
        let n = self.items.len() - 1;
        self.up(n);
    }

    /// Go `Pop`: the item with the highest priority; panics when empty, like Go.
    pub fn pop(&mut self) -> (T, f32) {
        let n = self.items.len() - 1;
        self.items.swap(0, n);
        self.down(0, n);
        let it = self.items.pop().unwrap();
        (it.value, it.priority)
    }

    /// Go `PopItem`.
    pub fn pop_item(&mut self) -> T {
        self.pop().0
    }

    /// Go `Empty`.
    pub fn empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Go `Size`.
    pub fn size(&self) -> usize {
        self.items.len()
    }

    /// Go `Reset`.
    pub fn reset(&mut self) {
        self.items.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pops_in_priority_order_with_go_heap_tie_order() {
        let mut q = Prque::new();
        for (v, p) in [("a", 1.0f32), ("b", 3.0), ("c", 2.0), ("d", 3.0), ("e", 3.0), ("f", 1.0)] {
            q.push(v, p);
        }
        assert_eq!(q.size(), 6);
        let mut order = Vec::new();
        while !q.empty() {
            order.push(q.pop_item());
        }
        // container/heap with Less = priority > priority: the order Go's prque produces for
        // this input (hand traced with up/down above).
        assert_eq!(order, vec!["b", "d", "e", "c", "a", "f"]);
    }
}
