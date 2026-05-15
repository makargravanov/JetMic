use std::collections::VecDeque;

#[derive(Debug)]
pub struct OverwriteRing<T> {
    items: VecDeque<T>,
    capacity: usize,
    overwritten: u64,
}

impl<T> OverwriteRing<T> {
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0, "overwrite ring capacity must be non-zero");
        Self {
            items: VecDeque::with_capacity(capacity),
            capacity,
            overwritten: 0,
        }
    }

    pub fn push(&mut self, item: T) {
        if self.items.len() == self.capacity {
            self.items.pop_front();
            self.overwritten += 1;
        }
        self.items.push_back(item);
    }

    pub fn pop(&mut self) -> Option<T> {
        self.items.pop_front()
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn overwritten(&self) -> u64 {
        self.overwritten
    }
}

#[cfg(test)]
mod tests {
    use super::OverwriteRing;

    #[test]
    fn overwrites_oldest_item() {
        let mut ring = OverwriteRing::new(2);
        ring.push(1);
        ring.push(2);
        ring.push(3);

        assert_eq!(ring.overwritten(), 1);
        assert_eq!(ring.pop(), Some(2));
        assert_eq!(ring.pop(), Some(3));
        assert_eq!(ring.pop(), None);
    }

    #[test]
    fn preserves_bounded_capacity() {
        let mut ring = OverwriteRing::new(2);
        for value in 0..10 {
            ring.push(value);
        }

        assert_eq!(ring.len(), 2);
        assert_eq!(ring.capacity(), 2);
    }
}
