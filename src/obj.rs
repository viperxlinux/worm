//! A named, reference-counted record in a single allocation: the counter,
//! the name and the fields sit side by side. Struct and enum values are
//! built from it, so making one allocates once, and the handle is one
//! pointer wide.
//!
//! This is the only module of the interpreter that uses `unsafe`; it is
//! `Rc<(name, [T])>` with the length kept in the allocation instead of in
//! the pointer.

use std::alloc::{self, Layout};
use std::cell::Cell;
use std::marker::PhantomData;
use std::ptr::{self, NonNull};

#[repr(C)]
struct Header<'a> {
    count: Cell<usize>,
    len: usize,
    name: &'a str,
}

pub struct Obj<'a, T> {
    head: NonNull<Header<'a>>,
    owns: PhantomData<T>,
}

/// Frees a half-built record if producing one of its fields panics.
struct Partial<T> {
    start: *mut u8,
    items: *mut T,
    written: usize,
    layout: Layout,
}

impl<T> Drop for Partial<T> {
    fn drop(&mut self) {
        // SAFETY: the first `written` fields were initialised, and `start`
        // was allocated with `layout`.
        unsafe {
            ptr::drop_in_place(ptr::slice_from_raw_parts_mut(self.items, self.written));
            alloc::dealloc(self.start, self.layout);
        }
    }
}

impl<'a, T> Obj<'a, T> {
    /// Where the fields start: the header, padded to the field alignment.
    const OFFSET: usize = {
        let align = std::mem::align_of::<T>();
        (std::mem::size_of::<Header>() + align - 1) / align * align
    };

    fn layout(len: usize) -> Layout {
        let fields = Layout::array::<T>(len).expect("record too large");
        let (layout, offset) = Layout::new::<Header>().extend(fields).expect("record too large");
        assert!(offset == Self::OFFSET);
        layout.pad_to_align()
    }

    /// A record with the fields the iterator yields; it must yield
    /// exactly as many as it announces.
    pub fn new(name: &'a str, fields: impl ExactSizeIterator<Item = T>) -> Self {
        let len = fields.len();
        let layout = Self::layout(len);
        // SAFETY: the layout is never empty (it holds a header).
        let start = unsafe { alloc::alloc(layout) };
        let Some(head) = NonNull::new(start as *mut Header<'a>) else { alloc::handle_alloc_error(layout) };
        // SAFETY: `OFFSET` is inside the allocation (or one past it when
        // there are no fields), and aligned for `T`.
        let items = unsafe { start.add(Self::OFFSET) } as *mut T;
        let mut partial = Partial { start, items, written: 0, layout };
        for field in fields.take(len) {
            // SAFETY: fewer than `len` fields were written so far.
            unsafe { items.add(partial.written).write(field) };
            partial.written += 1;
        }
        assert!(partial.written == len, "fewer fields than announced");
        std::mem::forget(partial);
        // SAFETY: the allocation starts with room for a header.
        unsafe { head.as_ptr().write(Header { count: Cell::new(1), len, name }) };
        Obj { head, owns: PhantomData }
    }

    #[inline(always)]
    fn header(&self) -> &Header<'a> {
        // SAFETY: the allocation lives as long as any handle to it.
        unsafe { self.head.as_ref() }
    }

    #[inline(always)]
    fn items(&self) -> *mut T {
        // SAFETY: as in `new`.
        unsafe { (self.head.as_ptr() as *mut u8).add(Self::OFFSET) as *mut T }
    }

    #[inline(always)]
    pub fn name(&self) -> &'a str {
        self.header().name
    }

    #[inline(always)]
    pub fn fields(&self) -> &[T] {
        // SAFETY: `len` fields were initialised by `new`; nobody can
        // change them while this handle is borrowed (see `get_mut`).
        unsafe { std::slice::from_raw_parts(self.items(), self.header().len) }
    }

    /// Is this the only handle?
    #[inline(always)]
    pub fn unique(&self) -> bool {
        self.header().count.get() == 1
    }

    /// The fields for writing, when nothing else shares the record.
    #[inline(always)]
    pub fn get_mut(&mut self) -> Option<&mut [T]> {
        if !self.unique() {
            return None;
        }
        // SAFETY: this is the only handle and it is borrowed mutably, so
        // no other reference to the fields exists.
        Some(unsafe { std::slice::from_raw_parts_mut(self.items(), self.header().len) })
    }

    /// The fields for writing; a shared record is copied first.
    pub fn fields_mut(&mut self) -> &mut [T]
    where
        T: Clone,
    {
        if !self.unique() {
            *self = Obj::new(self.name(), self.fields().iter().cloned());
        }
        self.get_mut().expect("unique after the copy")
    }
}

impl<T> Clone for Obj<'_, T> {
    #[inline(always)]
    fn clone(&self) -> Self {
        let count = &self.header().count;
        // More handles than addresses cannot exist unless they are leaked.
        count.set(count.get().checked_add(1).expect("too many references"));
        Obj { head: self.head, owns: PhantomData }
    }
}

impl<T> Drop for Obj<'_, T> {
    #[inline(always)]
    fn drop(&mut self) {
        let header = self.header();
        let count = header.count.get();
        if count > 1 {
            header.count.set(count - 1);
        } else {
            self.free();
        }
    }
}

impl<T> Obj<'_, T> {
    /// Kept out of line: dropping a value is everywhere, and most values
    /// are not records.
    #[inline(never)]
    fn free(&mut self) {
        let len = self.header().len;
        // SAFETY: this was the last handle: the fields are dropped once
        // and the memory is returned with the layout it was taken with.
        unsafe {
            ptr::drop_in_place(ptr::slice_from_raw_parts_mut(self.items(), len));
            alloc::dealloc(self.head.as_ptr() as *mut u8, Self::layout(len));
        }
    }
}

impl<T: PartialEq> PartialEq for Obj<'_, T> {
    fn eq(&self, other: &Self) -> bool {
        self.name() == other.name() && self.fields() == other.fields()
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for Obj<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{:?}", self.name(), self.fields())
    }
}

#[cfg(test)]
mod tests {
    use super::Obj;
    use std::cell::Cell;
    use std::rc::Rc;

    /// Counts how many of it are alive.
    #[derive(Debug, PartialEq)]
    struct Live(Rc<Cell<i64>>, u64);

    impl Live {
        fn new(alive: &Rc<Cell<i64>>, id: u64) -> Self {
            alive.set(alive.get() + 1);
            Live(alive.clone(), id)
        }
    }

    impl Clone for Live {
        fn clone(&self) -> Self {
            Live::new(&self.0, self.1)
        }
    }

    impl Drop for Live {
        fn drop(&mut self) {
            self.0.set(self.0.get() - 1);
        }
    }

    #[test]
    fn handle_is_one_pointer_and_fields_are_dropped_once() {
        assert_eq!(std::mem::size_of::<Option<Obj<u64>>>(), std::mem::size_of::<usize>());
        let alive = Rc::new(Cell::new(0));
        for len in [0u32, 1, 2, 3, 7, 100] {
            let a = Obj::new("T", (0..len).map(|i| Live::new(&alive, i as u64)));
            assert_eq!(alive.get(), len as i64);
            assert_eq!(a.name(), "T");
            assert_eq!(a.fields().len(), len as usize);
            assert!(a.fields().iter().enumerate().all(|(i, x)| x.1 == i as u64));
            let b = a.clone();
            assert!(!a.unique() && a == b);
            drop(a);
            assert_eq!(alive.get(), len as i64);
            assert!(b.unique());
            drop(b);
            assert_eq!(alive.get(), 0);
        }
    }

    #[test]
    fn a_shared_record_is_copied_before_a_write() {
        let alive = Rc::new(Cell::new(0));
        let mut a = Obj::new("P", (0..3u32).map(|i| Live::new(&alive, i as u64)));
        a.fields_mut()[0].1 = 10; // unique: changed in place
        assert_eq!(alive.get(), 3);
        let b = a.clone();
        assert!(a.get_mut().is_none());
        a.fields_mut()[1].1 = 20;
        assert_eq!(alive.get(), 6);
        assert_eq!(a.fields().iter().map(|x| x.1).collect::<Vec<_>>(), [10, 20, 2]);
        assert_eq!(b.fields().iter().map(|x| x.1).collect::<Vec<_>>(), [10, 1, 2]);
        assert!(a.unique() && b.unique() && a != b);
        drop((a, b));
        assert_eq!(alive.get(), 0);
    }

    #[test]
    fn wide_and_small_field_types_keep_their_alignment() {
        let a = Obj::new("B", [1u8, 2, 3].into_iter());
        assert_eq!(a.fields(), [1, 2, 3]);
        let b = Obj::new("W", [u128::MAX, 7].into_iter());
        assert_eq!(b.fields(), [u128::MAX, 7]);
        assert_eq!(b.fields().as_ptr() as usize % std::mem::align_of::<u128>(), 0);
        let c = Obj::new("S", [("x", String::from("one")), ("y", String::from("two"))].into_iter());
        assert_eq!(c.clone().fields()[1].1, "two");
    }

    #[test]
    fn a_panic_while_building_frees_what_was_built() {
        let alive = Rc::new(Cell::new(0));
        let counter = alive.clone();
        let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Obj::new("X", (0..5u32).map(|i| if i == 3 { panic!("stop") } else { Live::new(&counter, i as u64) }))
        }));
        assert!(built.is_err());
        assert_eq!(alive.get(), 0);
    }
}
