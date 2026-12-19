use crate::system::ReactiveSystemRef;

impl super::ReactiveSystem {
    /// Flush all queued effects
    pub fn flush(this: &ReactiveSystemRef<Self>) {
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
        let mut sys = this.borrow_mut();
        sys.notify_index = 0;
        sys.queued_length = 0;
    }

    /// Start a new batch
    pub fn start_batch(&mut self) {
        self.batch_depth += 1;
    }

    /// End the current batch and flush if needed
    pub fn end_batch(this: &ReactiveSystemRef<Self>) {
        let should_flush = {
            let mut sys = this.borrow_mut();
            sys.batch_depth -= 1;
            sys.batch_depth == 0
        };
        if should_flush {
            Self::flush(this);
        }
    }

    /// Decrement `batch_depth` without flushing (used when unwinding from a
    /// panic inside [`crate::batch`] so the thread's batch depth does not leak).
    pub fn abort_batch(&mut self) {
        self.batch_depth -= 1;
    }

    /// Count the number of nodes and links
    pub fn count(&self) -> (usize, usize) {
        (self.nodes.len(), self.links.len())
    }
}
