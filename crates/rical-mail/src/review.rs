//! The Review tab: a set of messages (what the Storage view picked) as a
//! list beside a reader, in a tab of its own. To look at them one by one,
//! pick some (`x`) and move them to the Trash (`d`, `u` undoes it).

use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    path::PathBuf,
    rc::Rc,
};

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use rical_maildir::{read, storage::Found, store::Role};
use rical_ui::{binds::Lookup, keys::key_of, palette};

use crate::{
    cmds,
    reader::Reader,
    run::{REGISTRY, StateValues},
    state::SharedState,
    storage::{How, Item, carry_out, message_widget, size_text},
    window::Window,
};

/// Rows of the list: more than this and the rest stay out (the list is
/// built from widgets, and a thousand is already more than is read).
pub const MOST: usize = 1000;

pub struct Review {
    pub root: gtk::Paned,
    page: RefCell<Option<adw::TabPage>>,
    main: Rc<Window>,
    state: SharedState,
    label: String,
    items: RefCell<Vec<Item>>,
    picked: RefCell<HashSet<PathBuf>>,
    list: gtk::ListBox,
    reader: Rc<Reader>,
    heading: gtk::Label,
    status: gtk::Label,
    /// The message the reader shows.
    shown: RefCell<Option<PathBuf>>,
    /// Rows are being filled: selecting one is not a choice.
    filling: Cell<bool>,
    pub history: RefCell<Vec<String>>,
    pending_keys: RefCell<Vec<rical_ui::binds::Key>>,
    me: RefCell<std::rc::Weak<Review>>,
}

/// Open a Review tab on `items`, with the one at `at` showing.
pub fn open(win: &Rc<Window>, items: Vec<Item>, label: &str, at: usize) {
    if items.is_empty() {
        win.toast("Nothing is picked");
        return;
    }
    let r = Review::new(win, items, label);
    let page = win.tabs.append(&r.root);
    let title: String = format!("Review: {label}").chars().take(28).collect();
    page.set_title(&title);
    page.set_icon(Some(&gio::ThemedIcon::new("system-search-symbolic")));
    *r.page.borrow_mut() = Some(page.clone());
    win.reviews.borrow_mut().push(r.clone());
    win.tabs.set_selected_page(&page);
    r.fill(at);
}

/// Open one message in a tab of its own: the reader, with no list.
pub fn open_one(win: &Rc<Window>, item: Item) {
    let title: String = item.subject.chars().take(28).collect();
    let r = Review::new(win, vec![item], "");
    r.root.set_position(0);
    if let Some(left) = r.root.start_child() {
        left.set_visible(false);
    }
    let page = win.tabs.append(&r.root);
    page.set_title(&title);
    page.set_icon(Some(&gio::ThemedIcon::new("mail-read-symbolic")));
    *r.page.borrow_mut() = Some(page.clone());
    win.reviews.borrow_mut().push(r.clone());
    win.tabs.set_selected_page(&page);
    r.fill(0);
    r.reader.body.grab_focus();
}

impl Review {
    fn new(main: &Rc<Window>, items: Vec<Item>, label: &str) -> Rc<Review> {
        let proportional = main.state.borrow().opts.proportional;
        let reader = Reader::new(proportional);
        let main_weak = Rc::downgrade(main);
        *reader.on_url.borrow_mut() = Some(Rc::new(move |url| {
            if let Some(w) = main_weak.upgrade()
                && let Err(e) = w.confirm_url(url)
            {
                w.toast(&e);
            }
        }));

        let heading = gtk::Label::builder()
            .xalign(0.0)
            .css_classes(["heading"])
            .margin_top(10)
            .margin_start(12)
            .margin_end(12)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .activate_on_single_click(true)
            .css_classes(["navigation-sidebar"])
            .build();
        list.set_can_focus(false);
        let scroll = gtk::ScrolledWindow::builder()
            .child(&list)
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let status = gtk::Label::builder()
            .xalign(0.0)
            .css_classes(["dim-label", "caption"])
            .margin_start(12)
            .margin_top(4)
            .margin_bottom(6)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let left = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .width_request(360)
            .build();
        left.append(&heading);
        left.append(&scroll);
        left.append(&status);

        let root = gtk::Paned::builder()
            .orientation(gtk::Orientation::Horizontal)
            .start_child(&left)
            .end_child(&reader.widget)
            .resize_start_child(false)
            .resize_end_child(true)
            .shrink_start_child(false)
            .shrink_end_child(false)
            .position(400)
            .wide_handle(true)
            .build();

        let r = Rc::new(Review {
            root,
            page: RefCell::new(None),
            state: main.state.clone(),
            main: main.clone(),
            label: label.to_owned(),
            items: RefCell::new(items),
            picked: RefCell::default(),
            list,
            reader,
            heading,
            status,
            shown: RefCell::new(None),
            filling: Cell::new(false),
            history: RefCell::default(),
            pending_keys: RefCell::default(),
            me: RefCell::default(),
        });
        *r.me.borrow_mut() = Rc::downgrade(&r);
        let weak = Rc::downgrade(&r);
        r.list.connect_row_selected(move |_, row| {
            if let (Some(r), Some(row)) = (weak.upgrade(), row)
                && !r.filling.get()
            {
                r.show(row.index() as usize);
            }
        });
        r
    }

    pub fn page(&self) -> Option<adw::TabPage> {
        self.page.borrow().clone()
    }

    fn toast(&self, text: &str) {
        self.main.toast(text);
    }

    /// The list drawn again from the items, with the one at `at` selected.
    fn fill(&self, at: usize) {
        self.filling.set(true);
        while let Some(c) = self.list.first_child() {
            self.list.remove(&c);
        }
        let items = self.items.borrow();
        let picked = self.picked.borrow();
        for i in items.iter().take(MOST) {
            self.list.append(&row_widget(i, picked.contains(&i.path)));
        }
        let n = items.len().min(MOST);
        let bytes: u64 = items.iter().map(|i| i.size).sum();
        self.heading.set_label(&format!(
            "{} · {} message{} · {}",
            self.label,
            n,
            if n == 1 { "" } else { "s" },
            size_text(bytes)
        ));
        drop((items, picked));
        self.filling.set(false);
        let at = at.min(n.saturating_sub(1));
        match self.list.row_at_index(at as i32) {
            Some(row) => {
                self.list.select_row(Some(&row));
                self.show(at);
            }
            None => {
                *self.shown.borrow_mut() = None;
                self.reader.clear();
            }
        }
        self.update_status();
    }

    fn update_status(&self) {
        let (n, picked) = (self.items.borrow().len(), self.picked.borrow().len());
        let more = if n > MOST {
            format!(" · the biggest {MOST} of {n}")
        } else {
            String::new()
        };
        self.status.set_label(&if picked > 0 {
            format!("{picked} picked · d moves them to the Trash · x picks · q closes{more}")
        } else {
            format!("j k move · x picks · d moves to the Trash · u undoes · q closes{more}")
        });
    }

    /// The message at `at`, in the reader.
    fn show(&self, at: usize) {
        let Some(path) = self.items.borrow().get(at).map(|i| i.path.clone()) else {
            return;
        };
        if self.shown.borrow().as_ref() == Some(&path) {
            return;
        }
        *self.shown.borrow_mut() = Some(path.clone());
        self.render(&path);
    }

    fn render(&self, path: &std::path::Path) {
        match read::open(path) {
            Ok(o) => {
                let in_contacts = o
                    .from
                    .first()
                    .is_some_and(|f| self.state.borrow().is_contact(&f.address));
                self.reader.show(&o, in_contacts, None, &[]);
            }
            Err(e) => {
                self.reader.clear();
                self.toast(&format!("{e:#}"));
            }
        }
    }

    fn selected(&self) -> Option<usize> {
        self.list.selected_row().map(|r| r.index() as usize)
    }

    fn move_row(&self, by: &str) {
        let n = self.items.borrow().len().min(MOST) as i32;
        if n == 0 {
            return;
        }
        let at = self.list.selected_row().map_or(0, |r| r.index());
        let to = match by {
            "next" => (at + 1).min(n - 1),
            "prev" => (at - 1).max(0),
            "first" => 0,
            "last" => n - 1,
            "page-down" => (at + 10).min(n - 1),
            "page-up" => (at - 10).max(0),
            _ => at,
        };
        if let Some(row) = self.list.row_at_index(to) {
            self.list.select_row(Some(&row));
            // scrolls it into view
            row.grab_focus();
        }
    }

    /// Pick or unpick: this message and move on, or all, or none.
    fn pick(&self, how: &str) {
        match how {
            "all" => {
                *self.picked.borrow_mut() = self
                    .items
                    .borrow()
                    .iter()
                    .take(MOST)
                    .map(|i| i.path.clone())
                    .collect();
            }
            "none" => self.picked.borrow_mut().clear(),
            _ => {
                let Some(at) = self.selected() else { return };
                let Some(path) = self.items.borrow().get(at).map(|i| i.path.clone()) else {
                    return;
                };
                let mut p = self.picked.borrow_mut();
                if !p.remove(&path) {
                    p.insert(path);
                }
                drop(p);
                self.fill_keeping(at + 1);
                return;
            }
        }
        let at = self.selected().unwrap_or(0);
        self.fill_keeping(at);
    }

    /// Redraw the rows (a mark changed) without the reader flashing.
    fn fill_keeping(&self, at: usize) {
        let shown = self.shown.borrow().clone();
        self.fill(at);
        // the reader keeps what it showed unless the selection moved
        if let (Some(s), Some(now)) = (shown, self.selected())
            && self.items.borrow().get(now).is_some_and(|i| i.path != s)
        {
            self.show(now);
        }
    }

    /// Move the picked messages (else the one selected) to the Trash.
    fn delete(self: &Rc<Self>) -> Result<(), String> {
        let items: Vec<Item> = {
            let all = self.items.borrow();
            let picked = self.picked.borrow();
            if picked.is_empty() {
                self.selected()
                    .and_then(|at| all.get(at).cloned())
                    .into_iter()
                    .collect()
            } else {
                all.iter()
                    .filter(|i| picked.contains(&i.path))
                    .cloned()
                    .collect()
            }
        };
        if items.is_empty() {
            return Err("no message is selected".into());
        }
        let at = self.selected().unwrap_or(0);
        // each to the Trash of its own account, found once per folder
        let mut dest: std::collections::HashMap<PathBuf, PathBuf> = Default::default();
        let work: Vec<(Item, How)> = items
            .into_iter()
            .map(|i| {
                let from = i
                    .path
                    .parent()
                    .and_then(std::path::Path::parent)
                    .map(std::path::Path::to_owned)
                    .unwrap_or_default();
                let to = dest
                    .entry(from)
                    .or_insert_with(|| self.state.borrow().folder_for(&i.path, Role::Trash))
                    .clone();
                (i, How::Trash(to))
            })
            .collect();
        self.main.quiet();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let done = gio::spawn_blocking(move || carry_out(work)).await;
            let Some(r) = weak.upgrade() else { return };
            let Ok(d) = done else {
                r.toast("Moving them stopped unexpectedly");
                return;
            };
            let gone: HashSet<PathBuf> = d.gone.iter().cloned().collect();
            r.items.borrow_mut().retain(|i| !gone.contains(&i.path));
            r.picked.borrow_mut().retain(|p| !gone.contains(p));
            *r.shown.borrow_mut() = None;
            let mut text = format!(
                "{} to the Trash ({}). u to undo",
                d.trashed,
                size_text(d.bytes)
            );
            if d.missing > 0 {
                text += &format!("; {} were already gone", d.missing);
            }
            if let Some(first) = d.failed.first() {
                text += &format!("; {} could not be moved: {first}", d.failed.len());
            }
            if d.undo.is_empty() {
                r.toast(&text);
            } else {
                r.main
                    .bulk_done(crate::state::Undo::Batch(d.undo), &d.gone, &text);
            }
            r.fill(at);
            r.main.storage_changed();
        });
        Ok(())
    }

    pub fn execute(self: &Rc<Self>, line: &str) -> Result<(), String> {
        let p = REGISTRY
            .parse(line, cmds::REVIEW)
            .map_err(|e| e.to_string())?;
        match p.spec {
            "row" => self.move_row(p.arg(0).unwrap_or("next")),
            "pick" => self.pick(p.arg(0).unwrap_or("toggle")),
            "delete" => self.delete()?,
            "undo" => {
                let back = self.main.undo_moved()?;
                self.restore(back);
                self.main.storage_changed();
            }
            "view" => {
                let html = match p.arg(0) {
                    Some("html") => true,
                    Some("text") => false,
                    _ => !self.reader.showing_html(),
                };
                self.reader.prefer_html.set(html);
                self.rerender();
            }
            "images" => {
                let path = self
                    .shown
                    .borrow()
                    .clone()
                    .ok_or("no message is selected")?;
                *self.reader.images_for.borrow_mut() = Some(path);
                self.rerender();
            }
            "storage" => crate::storage::open(&self.main),
            "tab" => self.main.tab_command(p.arg(0).unwrap_or("next"))?,
            "tab-close" => self.close_tab(),
            "settings" => crate::prefs::show(&self.main),
            "about" => self.main.execute_list("about")?,
            "help" => {
                rical_ui::help::dialog(&cmds::HELP, &self.main.binds, "review")
                    .present(Some(&self.main.window));
            }
            "quit" => self.main.execute_list("quit")?,
            other => return Err(format!("“{other}” is for the list of mail")),
        }
        Ok(())
    }

    /// Messages that came back from the Trash join the list again (the biggest
    /// first, as it is ordered), and the first of them is shown.
    fn restore(&self, paths: Vec<PathBuf>) {
        let back = rical_maildir::store::summaries_of(paths);
        if back.is_empty() {
            return;
        }
        let first = back[0].path.clone();
        {
            let mut items = self.items.borrow_mut();
            for s in back {
                items.push(Item {
                    from: s.from_shown().to_owned(),
                    subject: s.subject.clone(),
                    date: s.date,
                    size: s.size,
                    flagged: s.flags.flagged,
                    unread: s.unread(),
                    path: s.path,
                    keeper: None,
                });
            }
            items.sort_by_key(|i| std::cmp::Reverse(i.size));
        }
        *self.shown.borrow_mut() = None;
        let at = self
            .items
            .borrow()
            .iter()
            .position(|i| i.path == first)
            .unwrap_or(0);
        self.fill(at);
    }

    fn rerender(&self) {
        if let Some(path) = self.shown.borrow().clone() {
            self.render(&path);
        }
    }

    fn close_tab(&self) {
        if let Some(p) = self.page.borrow().clone() {
            self.main.tabs.close_page(&p);
        }
    }

    /// Keys here are bindings, as in the list: nothing is typed.
    pub fn handle_key(
        self: &Rc<Self>,
        keyval: gdk::Key,
        mods: gdk::ModifierType,
    ) -> glib::Propagation {
        use glib::Propagation::{Proceed, Stop};
        if self.main.window.visible_dialog().is_some() {
            return Proceed;
        }
        let Some(key) = key_of(keyval, mods) else {
            return Proceed;
        };
        let mut pending = self.pending_keys.borrow_mut();
        pending.push(key.clone());
        let look = |p: &[rical_ui::binds::Key]| match self.main.binds.lookup("review", p) {
            Lookup::None => self.main.binds.lookup("global", p),
            found => found,
        };
        let mut found = look(&pending);
        if matches!(found, Lookup::None) && pending.len() > 1 {
            pending.clear();
            pending.push(key);
            found = look(&pending);
        }
        match found {
            Lookup::Found(action) => {
                pending.clear();
                drop(pending);
                for line in &action.run {
                    if let Err(e) = self.execute(line) {
                        self.toast(&e);
                        return Stop;
                    }
                }
                if let Some(text) = &action.prefill {
                    palette::open(self, text);
                }
                Stop
            }
            Lookup::Prefix => Stop,
            Lookup::None => {
                pending.clear();
                Proceed
            }
        }
    }
}

impl palette::Host for Review {
    fn anchor(&self) -> gtk::Widget {
        self.heading.clone().upcast()
    }

    fn window(&self) -> adw::ApplicationWindow {
        self.main.window.clone()
    }

    fn complete(&self, line: &str) -> rical_ui::command::Completion {
        let state = self.state.borrow();
        REGISTRY.complete(line, cmds::REVIEW, &StateValues(&state))
    }

    fn execute(self: &Rc<Self>, line: &str) -> Result<(), String> {
        Review::execute(self, line)
    }

    fn history(&self) -> &RefCell<Vec<String>> {
        &self.history
    }

    fn focus_view(&self) {}

    fn placeholder(&self) -> &'static str {
        "command, e.g. delete, pick all, view, images"
    }
}

/// A row: the message as the Storage view lists it, with a mark if picked.
fn row_widget(i: &Item, picked: bool) -> gtk::Widget {
    let found = Found {
        path: i.path.clone(),
        folder: i
            .path
            .parent()
            .and_then(std::path::Path::parent)
            .map(std::path::Path::to_owned)
            .unwrap_or_default(),
        size: i.size,
        date: i.date,
        from: i.from.clone(),
        subject: i.subject.clone(),
        flagged: i.flagged,
        unread: i.unread,
    };
    let mark = gtk::Image::from_icon_name("object-select-symbolic");
    mark.set_visible(picked);
    mark.set_valign(gtk::Align::Center);
    mark.set_margin_start(8);
    let row = gtk::Box::builder().build();
    row.append(&mark);
    let w = message_widget(&found);
    w.set_hexpand(true);
    row.append(&w);
    row.upcast()
}
