//! Compact horizontal-first wrapping container modeled on `bar-anchor`'s
//! `kit::WrapBox`, using Coupler-specific GType names so badges and action
//! buttons hug their natural widths without `FlowBox` uniform-column gaps.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use std::cell::Cell;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct WrapLayout {
        pub col_gap: Cell<i32>,
        pub row_gap: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WrapLayout {
        const NAME: &'static str = "CouplerWrapLayout";
        type Type = super::WrapLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for WrapLayout {}

    impl LayoutManagerImpl for WrapLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let col_gap = self.col_gap.get();
            let row_gap = self.row_gap.get();
            let mut max_child_w = 0;
            let mut sum_w = 0;
            let mut items = vec![];
            let mut child = widget.first_child();
            while let Some(c) = child {
                if c.should_layout() {
                    let (min_w, nat_w, _, _) = c.measure(gtk::Orientation::Horizontal, -1);
                    let w = nat_w.max(min_w);
                    max_child_w = max_child_w.max(min_w);
                    sum_w += w;
                    items.push((c.clone(), min_w, w));
                }
                child = c.next_sibling();
            }
            if items.is_empty() {
                return (0, 0, -1, -1);
            }
            let nat_total_w = sum_w + col_gap * (items.len() as i32 - 1);
            if orientation == gtk::Orientation::Horizontal {
                return (max_child_w, nat_total_w, -1, -1);
            }
            let avail = if for_size < 0 { nat_total_w } else { for_size };
            let mut x = 0;
            let mut line_h = 0;
            let mut total_h = 0;
            for (i, (c, min_w, w)) in items.into_iter().enumerate() {
                let cw = w.min(avail.max(min_w));
                let h_for = if for_size >= 0 { cw } else { -1 };
                let (min_h, nat_h, _, _) = c.measure(gtk::Orientation::Vertical, h_for);
                let h = nat_h.max(min_h);
                if i > 0 && x + col_gap + cw > avail {
                    total_h += line_h + row_gap;
                    x = cw;
                    line_h = h;
                } else {
                    if i > 0 {
                        x += col_gap;
                    }
                    x += cw;
                    line_h = line_h.max(h);
                }
            }
            total_h += line_h;
            (total_h, total_h, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, _height: i32, _baseline: i32) {
            let col_gap = self.col_gap.get();
            let row_gap = self.row_gap.get();
            let avail = width.max(1);
            let mut items = vec![];
            let mut child = widget.first_child();
            while let Some(c) = child {
                if c.should_layout() {
                    let (min_w, nat_w, _, _) = c.measure(gtk::Orientation::Horizontal, -1);
                    let cw = nat_w.max(min_w).min(avail.max(min_w));
                    let (min_h, nat_h, _, _) = c.measure(gtk::Orientation::Vertical, cw);
                    items.push((c.clone(), cw, nat_h.max(min_h)));
                }
                child = c.next_sibling();
            }
            type WrapItem = (gtk::Widget, i32, i32);
            let mut rows: Vec<(i32, Vec<WrapItem>)> = vec![];
            let mut x = 0;
            let mut row_h = 0;
            let mut cur: Vec<WrapItem> = vec![];
            for (c, cw, ch) in items {
                if !cur.is_empty() && x + col_gap + cw > avail {
                    rows.push((row_h, cur));
                    cur = vec![(c, cw, ch)];
                    x = cw;
                    row_h = ch;
                } else {
                    if !cur.is_empty() {
                        x += col_gap;
                    }
                    x += cw;
                    row_h = row_h.max(ch);
                    cur.push((c, cw, ch));
                }
            }
            if !cur.is_empty() {
                rows.push((row_h, cur));
            }
            let mut y = 0;
            for (rh, row) in rows {
                let mut rx = 0;
                for (c, cw, ch) in row {
                    let cy = y + (rh - ch) / 2;
                    let alloc = gtk::Allocation::new(rx, cy, cw, ch);
                    c.size_allocate(&alloc, -1);
                    rx += cw + col_gap;
                }
                y += rh + row_gap;
            }
        }
    }

    #[derive(Default)]
    pub struct WrapBox;

    #[glib::object_subclass]
    impl ObjectSubclass for WrapBox {
        const NAME: &'static str = "CouplerWrapBox";
        type Type = super::WrapBox;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for WrapBox {
        fn dispose(&self) {
            while let Some(c) = self.obj().first_child() {
                c.unparent();
            }
        }
    }

    impl WidgetImpl for WrapBox {}
}

glib::wrapper! {
    pub struct WrapLayout(ObjectSubclass<imp::WrapLayout>)
        @extends gtk::LayoutManager;
}

impl WrapLayout {
    pub fn new(col_gap: i32, row_gap: i32) -> Self {
        let obj: Self = glib::Object::new();
        obj.imp().col_gap.set(col_gap.max(0));
        obj.imp().row_gap.set(row_gap.max(0));
        obj
    }
}

glib::wrapper! {
    pub struct WrapBox(ObjectSubclass<imp::WrapBox>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl WrapBox {
    pub fn new(col_gap: i32, row_gap: i32) -> Self {
        let obj: Self = glib::Object::new();
        obj.set_layout_manager(Some(WrapLayout::new(col_gap, row_gap)));
        obj
    }

    pub fn append(&self, child: &impl IsA<gtk::Widget>) {
        child.set_parent(self);
    }
}
