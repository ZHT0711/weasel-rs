//! 无锁的单生产者单消费者（SPSC）有界队列：读写两端互相独立，任一端阻塞都不会导致另一端等待。

use std::{
    marker::PhantomData,
    ptr,
    sync::{
        Mutex,
        atomic::{AtomicPtr, AtomicUsize, Ordering},
    },
};

/// 单生产者单消费者环形队列：必须保证仅由一个线程调用 [`Self::push`]，另一个线程调用读取方法，否则无法保证顺序与内存安全。
pub(crate) struct Queue<Item, const CAPACITY: usize> {
    /// 环形槽位数组：空指针表示空槽，非空指针由 `Box::into_raw` 分配，由消费者取出后负责释放。
    slots: [AtomicPtr<Item>; CAPACITY],
    /// 下一次写入的槽位索引。
    pushed: AtomicUsize,
    /// 下一次读取的槽位索引。
    taken: AtomicUsize,
    /// `AtomicPtr` 本身不约束元素跨线程传递，这里借助 `PhantomData<Mutex<Item>>` 要求 `Item: Send`。
    items: PhantomData<Mutex<Item>>,
}

impl<Item, const CAPACITY: usize> Default for Queue<Item, CAPACITY> {
    fn default() -> Self {
        Self {
            slots: [const { AtomicPtr::new(ptr::null_mut()) }; CAPACITY],
            pushed: AtomicUsize::new(0),
            taken: AtomicUsize::new(0),
            items: PhantomData,
        }
    }
}

impl<Item, const CAPACITY: usize> Queue<Item, CAPACITY> {
    /// 向队尾推入元素；若队列已满则返回 `Err(item)` 将元素交还给调用方。
    pub fn push(&self, item: Item) -> Result<(), Item> {
        let position = self.pushed.load(Ordering::Relaxed);
        let Some(slot) = self.slots.get(position) else {
            return Err(item);
        };
        if !slot.load(Ordering::Acquire).is_null() {
            return Err(item);
        }
        slot.store(Box::into_raw(Box::new(item)), Ordering::Release);
        self.pushed.store(Self::after(position), Ordering::Relaxed);
        Ok(())
    }

    pub fn pop(&self) -> Option<Item> {
        let position = self.taken.load(Ordering::Relaxed);
        let slot = self.slots.get(position)?;
        let item = slot.swap(ptr::null_mut(), Ordering::AcqRel);
        if item.is_null() {
            return None;
        }
        self.taken.store(Self::after(position), Ordering::Relaxed);
        // SAFETY: 该指针由 `push` 通过 `Box::into_raw` 写入，且经原子 swap 取出后仅由当前消费者独占。
        Some(*unsafe { Box::from_raw(item) })
    }

    pub fn is_empty(&self) -> bool {
        self.slots
            .get(self.taken.load(Ordering::Relaxed))
            .is_none_or(|slot| slot.load(Ordering::Acquire).is_null())
    }

    fn after(position: usize) -> usize {
        (position + 1) % CAPACITY
    }
}

impl<Item, const CAPACITY: usize> Drop for Queue<Item, CAPACITY> {
    fn drop(&mut self) {
        while self.pop().is_some() {}
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, thread};

    use super::*;

    const CAPACITY: usize = 4;

    #[test]
    fn items_arrive_once_and_in_order() {
        const SENT: usize = 100_000;
        let queue = Queue::<usize, CAPACITY>::default();
        thread::scope(|scope| {
            scope.spawn(|| {
                for mut item in 0..SENT {
                    while let Err(refused) = queue.push(item) {
                        item = refused;
                        thread::yield_now();
                    }
                }
            });
            for expected in 0..SENT {
                while queue.is_empty() {
                    thread::yield_now();
                }
                assert_eq!(queue.pop(), Some(expected));
            }
        });
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn a_full_queue_refuses_and_dropping_it_releases_everything() {
        let item = Arc::new(());
        let queue = Queue::<_, CAPACITY>::default();
        // 先推入并弹出一个元素，使后续填满队列时索引发生回绕
        assert!(queue.push(item.clone()).is_ok() && queue.pop().is_some());
        for _ in 0..CAPACITY {
            assert!(queue.push(item.clone()).is_ok());
        }
        assert!(queue.push(item.clone()).is_err());
        assert_eq!(Arc::strong_count(&item), CAPACITY + 1);
        drop(queue);
        assert_eq!(Arc::strong_count(&item), 1);
    }
}
