//! Sent-message history with a cursor (Alt+Up / Alt+Down in the editor).

#[derive(Debug, Clone)]
pub struct History<T> {
    items: Vec<T>,
    index: Option<usize>,
    capacity: usize,
}

impl<T: PartialEq + Clone> History<T> {
    pub fn new(capacity: usize) -> Self {
        Self { items: Vec::new(), index: None, capacity: capacity.max(1) }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.index = None;
    }

    /// Append unless equal to the last entry; the cursor moves to the newest item.
    pub fn push(&mut self, item: T) {
        if self.items.last() != Some(&item) {
            if self.items.len() == self.capacity {
                self.items.remove(0);
            }
            self.items.push(item);
        }
        self.index = Some(self.items.len() - 1);
    }

    pub fn current(&self) -> Option<&T> {
        self.index.map(|i| &self.items[i])
    }

    /// Step to the older entry. With a single entry it returns that entry.
    pub fn older(&mut self) -> Option<&T> {
        let i = self.index?;
        let i = i.saturating_sub(1);
        self.index = Some(i);
        self.items.get(i)
    }

    pub fn newer(&mut self) -> Option<&T> {
        let i = self.index?;
        if i + 1 >= self.items.len() {
            return None;
        }
        self.index = Some(i + 1);
        self.items.get(i + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigates_and_dedupes() {
        let mut h = History::new(10);
        assert!(h.older().is_none());
        h.push("a");
        h.push("a");
        h.push("b");
        assert_eq!(h.len(), 2);
        assert_eq!(h.older(), Some(&"a"));
        assert_eq!(h.older(), Some(&"a"));
        assert_eq!(h.newer(), Some(&"b"));
        assert_eq!(h.newer(), None);
        h.clear();
        assert!(h.current().is_none());
    }

    #[test]
    fn respects_capacity() {
        let mut h = History::new(2);
        h.push(1);
        h.push(2);
        h.push(3);
        assert_eq!(h.len(), 2);
        assert_eq!(h.older(), Some(&2));
    }
}
