use crate::flags::ReactiveFlags;
use crate::system::ReactiveSystemRef;

impl super::ReactiveSystem {
    /// Flush all queued effects
    pub fn flush(this: &ReactiveSystemRef<Self>) {
        // Unwind guard: if an effect panics mid-flush, restore `WATCHING |
        // RECURSED` on every remaining queued effect (since `notify()` cleared
        // `WATCHING`) and reset queue indices so future flushes work cleanly.
        struct FlushGuard<'a> {
            this: &'a ReactiveSystemRef<super::ReactiveSystem>,
        }
        impl Drop for FlushGuard<'_> {
            #[inline(always)]
            fn drop(&mut self) {
                let mut sys = self.this.borrow_mut();
                if sys.notify_index < sys.queued_length {
                    Self::restore_remaining(&mut sys);
                }
                sys.notify_index = 0;
                sys.queued_length = 0;
            }
        }
        impl FlushGuard<'_> {
            #[cold]
            #[inline(never)]
            fn restore_remaining(sys: &mut super::ReactiveSystem) {
                while sys.notify_index < sys.queued_length {
                    let effect = sys.queued[sys.notify_index];
                    sys.notify_index += 1;
                    if let Some(idx) = sys.nodes.resolve(effect) {
                        let hot = sys.nodes.hot_mut(idx);
                        hot.flags = hot.flags | ReactiveFlags::WATCHING | ReactiveFlags::RECURSED;
                    }
                }
            }
        }

        let _guard = FlushGuard { this };
        loop {
            let effect = {
                let mut sys = this.borrow_mut();
                if sys.notify_index >= sys.queued_length {
                    break;
                }
                let effect = sys.queued[sys.notify_index];
                sys.notify_index += 1;
                effect
            };
            // run() executes the effect body (user code) — no borrow held.
            Self::run(this, effect);
        }
    }

    /// Start a new batch
    pub fn start_batch(&mut self) {
        self.batch_depth += 1;
    }

    /// End the current batch and flush if needed
    pub fn end_batch(this: &ReactiveSystemRef<Self>) {
        let should_flush = {
            let mut sys = this.borrow_mut();
            sys.batch_depth = sys
                .batch_depth
                .checked_sub(1)
                .expect("end_batch called without matching start_batch");
            sys.batch_depth == 0
        };
        if should_flush {
            Self::flush(this);
        }
    }

    /// Decrement `batch_depth` without flushing (used when unwinding from a
    /// panic inside [`crate::batch`] so the thread's batch depth does not leak).
    pub fn abort_batch(&mut self) {
        self.batch_depth = self.batch_depth.saturating_sub(1);
        if self.batch_depth == 0 {
            while self.notify_index < self.queued_length {
                let effect = self.queued[self.notify_index];
                self.notify_index += 1;
                if let Some(idx) = self.nodes.resolve(effect) {
                    let hot = self.nodes.hot_mut(idx);
                    hot.flags = hot.flags | ReactiveFlags::WATCHING | ReactiveFlags::RECURSED;
                }
            }
            self.notify_index = 0;
            self.queued_length = 0;
        }
    }

    /// Count the number of nodes and links
    pub fn count(&self) -> (usize, usize) {
        (self.nodes.len(), self.links.len())
    }
}
