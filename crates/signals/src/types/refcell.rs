#[cfg(feature = "serde")]
use serde::Serializer;
#[cfg(all(feature = "serde", debug_assertions))]
use serde::ser::SerializeStruct;
#[cfg(debug_assertions)]
use std::cell::{Cell, RefCell as StdRefCell};
use std::cell::UnsafeCell;
#[cfg(not(debug_assertions))]
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};

/// A clone of the standard library's `RefCell` type.
pub struct RefCell<T: ?Sized> {
    borrow: BorrowFlag,
    value: UnsafeCell<T>,
}

#[cfg(debug_assertions)]
pub type Location = &'static std::panic::Location<'static>;

#[cfg(debug_assertions)]
#[track_caller]
pub fn caller() -> Location {
    std::panic::Location::caller()
}

#[cfg(all(feature = "serde", debug_assertions))]
pub fn serialize_location<S>(location: &Location, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let mut state = serializer.serialize_struct("Location", 3)?;
    state.serialize_field("file", location.file())?;
    state.serialize_field("line", &location.line())?;
    state.serialize_field("col", &location.column())?;
    state.end()
}

#[cfg(not(debug_assertions))]
pub type Location = ();

#[cfg(not(debug_assertions))]
#[inline(always)]
pub fn caller() -> () {}

#[cfg(all(feature = "serde", not(debug_assertions)))]
pub fn serialize_location<S>(_: &Location, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    use serde::ser::SerializeTuple;
    serializer.serialize_tuple(0)?.end()
}

// Values [1, MAX-1] represent the number of `Ref` active
// (will not outgrow its range since `usize` is the size of the address space)
struct BorrowFlag {
    #[cfg(debug_assertions)]
    flag: Cell<usize>,

    #[cfg(debug_assertions)]
    locations: StdRefCell<Vec<Location>>,
}

#[cfg(debug_assertions)]
const UNUSED: usize = 0;
#[cfg(debug_assertions)]
const WRITING: usize = !0;

impl<T> RefCell<T> {
    /// Creates a new `RefCell` containing `value`.
    pub fn new(value: T) -> RefCell<T> {
        RefCell {
            borrow: BorrowFlag::new(),
            value: UnsafeCell::new(value),
        }
    }
}

impl<T: ?Sized> RefCell<T> {
    /// Immutably borrows the wrapped value.
    ///
    /// The borrow lasts until the returned `Ref` exits scope. Multiple
    /// immutable borrows can be taken out at the same time.
    ///
    /// # Panics
    ///
    /// Panics if the value is currently mutably borrowed.
    #[cfg_attr(debug_assertions, inline(never))]
    #[track_caller]
    pub fn borrow<'a>(&'a self) -> Ref<'a, T> {
        match BorrowRef::new(&self.borrow) {
            Some(b) => Ref {
                _value: unsafe { &*self.value.get() },
                _borrow: b,
            },
            None => self.panic("mutably borrowed"),
        }
    }

    /// Mutably borrows the wrapped value.
    ///
    /// The borrow lasts until the returned `RefMut` exits scope. The value
    /// cannot be borrowed while this borrow is active.
    ///
    /// # Panics
    ///
    /// Panics if the value is currently borrowed.
    #[cfg_attr(debug_assertions, inline(never))]
    #[track_caller]
    pub fn borrow_mut<'a>(&'a self) -> RefMut<'a, T> {
        match BorrowRefMut::new(&self.borrow) {
            Some(b) => RefMut {
                _value: unsafe { &mut *self.value.get() },
                _borrow: b,
            },
            None => self.panic("borrowed"),
        }
    }

    #[cfg(not(debug_assertions))]
    fn panic(&self, msg: &str) -> ! {
        panic!("RefCell<T> already {}", msg)
    }

    #[cfg(debug_assertions)]
    #[allow(unused_must_use)]
    fn panic(&self, msg: &str) -> ! {
        let mut msg = format!("RefCell<T> already {}", msg);
        let locations = self.borrow.locations.borrow();
        if locations.len() > 0 {
            msg.push_str("\ncurrent active borrows: \n");
            for b in locations.iter() {
                msg.push_str(&format!(
                    "-------------------------\n{}:{}:{}\n",
                    b.file(),
                    b.line(),
                    b.column()
                ));
            }
            msg.push_str("\n\n");
        }
        panic!("{}", msg)
    }
}

#[cfg(not(debug_assertions))]
impl BorrowFlag {
    #[inline]
    fn new() -> BorrowFlag {
        BorrowFlag {}
    }
}

#[cfg(debug_assertions)]
impl BorrowFlag {
    fn new() -> BorrowFlag {
        BorrowFlag {
            flag: Cell::new(UNUSED),
            locations: StdRefCell::new(Vec::new()),
        }
    }

    fn push(&self, caller: Location) {
        self.locations.borrow_mut().push(caller);
    }

    fn pop(&self) {
        self.locations.borrow_mut().pop();
    }
}

unsafe impl<T: ?Sized> Send for RefCell<T> where T: Send {}

impl<T: Clone> Clone for RefCell<T> {
    #[inline]
    fn clone(&self) -> RefCell<T> {
        RefCell::new(self.borrow().clone())
    }
}

impl<T: Default> Default for RefCell<T> {
    #[inline]
    fn default() -> RefCell<T> {
        RefCell::new(Default::default())
    }
}

impl<T: ?Sized + PartialEq> PartialEq for RefCell<T> {
    #[inline]
    fn eq(&self, other: &RefCell<T>) -> bool {
        *self.borrow() == *other.borrow()
    }
}

impl<T: ?Sized + Eq> Eq for RefCell<T> {}

struct BorrowRef<'b> {
    #[cfg(debug_assertions)]
    borrow: &'b BorrowFlag,
    #[cfg(not(debug_assertions))]
    _marker: PhantomData<&'b BorrowFlag>,
}

impl<'b> BorrowRef<'b> {
    #[cfg_attr(debug_assertions, inline(never))]
    #[cfg_attr(not(debug_assertions), inline)]
    #[track_caller]
    fn new(_borrow: &'b BorrowFlag) -> Option<BorrowRef<'b>> {
        // Borrow checking is debug-only by design: the reactive system pays
        // one guard pair per reentrancy boundary (getter/effect/update
        // callbacks), which measured ~25% on the propagation benchmark.
        // Release relies on the phase-borrow discipline that debug builds,
        // the test suite, and Miri enforce.
        #[cfg(debug_assertions)]
        {
            let flag = _borrow.flag.get();
            if flag == WRITING {
                return None;
            }
            _borrow.flag.set(flag + 1);
            _borrow.push(caller());
            return Some(BorrowRef { borrow: _borrow });
        }
        #[cfg(not(debug_assertions))]
        Some(BorrowRef {
            _marker: PhantomData,
        })
    }
}

impl<'b> Drop for BorrowRef<'b> {
    #[inline]
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        {
            let flag = self.borrow.flag.get();
            debug_assert!(flag != WRITING && flag != UNUSED);
            self.borrow.flag.set(flag - 1);
            self.borrow.pop();
        }
    }
}

/// Wraps a borrowed reference to a value in a `RefCell` box.
/// A wrapper type for an immutably borrowed value from a `RefCell<T>`.
///
/// See the [module-level documentation](index.html) for more.

pub struct Ref<'b, T: ?Sized + 'b> {
    // FIXME #12808: strange name to try to avoid interfering with
    // field accesses of the contained type via Deref
    _value: &'b T,
    _borrow: BorrowRef<'b>,
}

impl<'b, T: ?Sized> Deref for Ref<'b, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self._value
    }
}

struct BorrowRefMut<'b> {
    #[cfg(debug_assertions)]
    borrow: &'b BorrowFlag,
    #[cfg(not(debug_assertions))]
    _marker: PhantomData<&'b BorrowFlag>,
}

impl<'b> BorrowRefMut<'b> {
    #[cfg_attr(debug_assertions, inline(never))]
    #[cfg_attr(not(debug_assertions), inline)]
    #[track_caller]
    fn new(_borrow: &'b BorrowFlag) -> Option<BorrowRefMut<'b>> {
        // See BorrowRef::new: checking is debug-only.
        #[cfg(debug_assertions)]
        {
            if _borrow.flag.get() != UNUSED {
                return None;
            }
            _borrow.flag.set(WRITING);
            _borrow.push(caller());
            return Some(BorrowRefMut { borrow: _borrow });
        }
        #[cfg(not(debug_assertions))]
        Some(BorrowRefMut {
            _marker: PhantomData,
        })
    }
}

impl<'b> Drop for BorrowRefMut<'b> {
    #[inline]
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        {
            debug_assert!(self.borrow.flag.get() == WRITING);
            self.borrow.flag.set(UNUSED);
            self.borrow.pop();
        }
    }
}

/// A wrapper type for a mutably borrowed value from a `RefCell<T>`.
pub struct RefMut<'b, T: ?Sized + 'b> {
    // FIXME #12808: strange name to try to avoid interfering with
    // field accesses of the contained type via Deref
    _value: &'b mut T,
    _borrow: BorrowRefMut<'b>,
}

impl<'b, T: ?Sized> Deref for RefMut<'b, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self._value
    }
}

impl<'b, T: ?Sized> DerefMut for RefMut<'b, T> {
    fn deref_mut(&mut self) -> &mut T {
        self._value
    }
}
