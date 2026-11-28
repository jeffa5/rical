//! What the app knows: the folders and the messages in the one shown, how
//! they are arranged and filtered, which is selected, and what can be undone.

use std::{cell::RefCell, collections::HashMap, path::PathBuf, rc::Rc};

use rical_cards::Books;
use rical_maildir::{
    addr::Mailbox,
    flags::Flags,
    read::Opened,
    search::Query,
    store::{self, Folder, Role, Summary},
    thread::{self, Row},
};

use crate::config::Options;

/// Where the list is looking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// A folder, by its path.
    Folder(PathBuf),
    /// What rical-mail-queue has queued to send.
    Outbox,
    /// Every folder of one kind across the accounts (all inboxes…).
    Unified(Role),
    /// The messages a search found, by its query.
    Search(String),
    /// Messages picked from anywhere (the Storage view's), as a list of their own.
    Found(String),
}

/// Someone to complete an address with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub name: String,
    pub address: String,
    /// In the address book, not just written to or heard from.
    pub contact: bool,
}

impl Person {
    pub fn mailbox(&self) -> Mailbox {
        Mailbox::new(&self.name, &self.address)
    }
}

/// A change that can be undone.
#[derive(Debug, Clone)]
pub enum Undo {
    Moved {
        now: PathBuf,
        back_to: PathBuf,
    },
    Flags {
        now: PathBuf,
        before: Flags,
    },
    /// A copy of a message that was removed because another stays: undone
    /// by copying that one back into the folder.
    Removed {
        keeper: PathBuf,
        folder: PathBuf,
        flags: Flags,
    },
    /// Several at once, undone together.
    Batch(Vec<Undo>),
}

pub struct State {
    pub opts: Options,
    pub root: PathBuf,
    pub folders: Vec<Folder>,
    pub place: Place,
    /// Every message in the place, newest first.
    pub messages: Vec<Summary>,
    /// The messages as shown: conversations or not.
    pub rows: Vec<Row>,
    /// What the search leaves of `rows`: positions in it.
    pub shown: Vec<usize>,
    pub query: String,
    pub threaded: bool,
    /// What the list is ordered by, and whether the other way round.
    pub sort: thread::SortKey,
    pub sort_reverse: bool,
    /// Messages answered to all (by Message-ID): no Maildir flag says
    /// so, so it is kept here, in [`replied_all_file`].
    pub replied_all: std::collections::HashSet<String>,
    /// Conversations folded to their first message, by that message.
    pub folded: std::collections::HashSet<PathBuf>,
    /// For the first message of each conversation: how many it has, how many unread.
    pub thread_info: HashMap<PathBuf, (usize, usize)>,
    pub selected: Option<PathBuf>,
    /// The message in the reader.
    pub opened: Option<Rc<Opened>>,
    /// What to say under each message of the Outbox.
    pub outbox_notes: HashMap<PathBuf, String>,
    pub people: Vec<Person>,
    pub books: Option<Books>,
    /// The calendars, to compare an invitation with what is there.
    pub undo: Vec<Undo>,
    /// Counts the readings of a place, so a slow one that finishes late is dropped.
    pub generation: u64,
    /// Messages picked to act on together.
    pub picked: std::collections::BTreeSet<PathBuf>,
    /// The message last sent, while it can still be taken back.
    pub last_sent: Option<(String, rical_maildir::compose::Draft)>,
    /// Where the list was before a search, to go back to.
    pub before_search: Option<Place>,
}

pub type SharedState = Rc<RefCell<State>>;

impl State {
    pub fn new(opts: Options, root: PathBuf, books: Option<Books>) -> State {
        let threaded = opts.threads;
        // how it was left last time, else the setting
        let (mut sort, mut sort_reverse) = (opts.sort, opts.sort_reverse);
        if let Some(saved) = rical_ui::uistate::get("sort") {
            let mut w = saved.split_whitespace();
            if let Some(k) = w.next().and_then(thread::SortKey::parse) {
                sort = k;
                sort_reverse = w.next() == Some("reverse");
            }
        }
        let mut s = State {
            opts,
            root,
            folders: Vec::new(),
            place: Place::Outbox,
            messages: Vec::new(),
            rows: Vec::new(),
            shown: Vec::new(),
            query: String::new(),
            threaded,
            sort,
            sort_reverse,
            folded: Default::default(),
            replied_all: load_replied_all(),
            thread_info: HashMap::new(),
            selected: None,
            opened: None,
            outbox_notes: HashMap::new(),
            people: Vec::new(),
            books,
            undo: Vec::new(),
            generation: 0,
            picked: Default::default(),
            last_sent: None,
            before_search: None,
        };
        // counted as the header index has them; the window counts them
        // again away from it
        s.folders_from_index();
        s.build_people();
        let first = s
            .folders
            .iter()
            .find(|f| f.role == Role::Inbox)
            .or(s.folders.first())
            .map(|f| f.path.clone());
        s.place = if s.folders.iter().any(|f| f.role == Role::Inbox) {
            Place::Unified(Role::Inbox)
        } else {
            first.map_or(Place::Outbox, Place::Folder)
        };
        // the messages are read by the window, away from it
        s.arrange();
        s
    }

    /// The folders, with their counts from the header index (as they
    /// were when each was last listed) where it has them.
    pub fn folders_from_index(&mut self) {
        let found = match crate::load::cache_dir() {
            Some(dir) => store::folders_indexed(&self.root, &dir),
            None => store::folders(&self.root),
        };
        match found {
            Ok(f) => self.folders = f,
            Err(e) => log::warn!("{}: {e:#}", self.root.display()),
        }
    }

    pub fn folder(&self) -> Option<&Folder> {
        match &self.place {
            Place::Folder(p) => self.folders.iter().find(|f| &f.path == p),
            Place::Outbox | Place::Search(_) | Place::Found(_) | Place::Unified(_) => None,
        }
    }

    pub fn place_name(&self) -> String {
        match &self.place {
            Place::Outbox => "Outbox".to_owned(),
            Place::Search(q) => format!("Search: {q}"),
            Place::Found(label) => label.clone(),
            Place::Unified(r) => unified_title(*r).to_owned(),
            Place::Folder(_) => self.folder().map_or("Mail".to_owned(), |f| f.name.clone()),
        }
    }

    pub fn folder_with_role(&self, role: Role) -> Option<&Folder> {
        self.folders.iter().find(|f| f.role == role)
    }

    /// A folder by what is typed: its name, case ignored, or the end of it.
    pub fn find_folder(&self, name: &str) -> Option<&Folder> {
        let n = name.trim().to_lowercase();
        self.folders
            .iter()
            .find(|f| f.name.to_lowercase() == n)
            .or_else(|| {
                self.folders
                    .iter()
                    .find(|f| f.name.to_lowercase().ends_with(&format!("/{n}")))
            })
            .or_else(|| {
                self.folders
                    .iter()
                    .find(|f| f.name.to_lowercase().starts_with(&n))
            })
    }

    /// The folder drafts are kept in, as set or by its name.
    pub fn drafts_folder(&self) -> PathBuf {
        self.opts
            .drafts
            .as_deref()
            .and_then(|d| self.find_folder(d))
            .or_else(|| self.folder_with_role(Role::Drafts))
            .map_or_else(|| self.root.join("Drafts"), |f| f.path.clone())
    }

    pub fn in_drafts(&self) -> bool {
        self.folder().is_some_and(|f| f.role == Role::Drafts)
            || self.place == Place::Unified(Role::Drafts)
    }

    pub fn in_trash(&self) -> bool {
        self.folder().is_some_and(|f| f.role == Role::Trash)
            || self.place == Place::Unified(Role::Trash)
    }

    /// Read the messages of the place again.
    #[cfg(test)]
    pub fn reload_messages(&mut self) {
        let job = self.load_job();
        self.apply_loaded(job.run());
    }

    /// How many messages wait in the send queue.
    pub fn outbox_count(&self) -> usize {
        rical_mail_queue::queue::Queue::open(&self.opts.queue)
            .and_then(|q| q.list())
            .map_or(0, |l| l.len())
    }

    /// How the list is laid out: in conversations or not, and the order.
    pub fn layout(&self) -> Layout {
        Layout {
            threaded: self.threaded
                && !matches!(
                    self.place,
                    Place::Outbox | Place::Search(_) | Place::Found(_)
                ),
            sort: self.sort,
            reverse: self.sort_reverse,
        }
    }

    /// Lay the messages out and apply the search.
    pub fn arrange(&mut self) {
        self.rows = self.layout().rows(&self.messages);
        self.arranged();
    }

    /// With the rows laid out: count the conversations, apply the search.
    pub fn arranged(&mut self) {
        // how big each conversation is, and how much of it is unread
        self.thread_info.clear();
        let mut at = 0;
        while at < self.rows.len() {
            let mut end = at + 1;
            while end < self.rows.len() && !self.rows[end].head {
                end += 1;
            }
            if end - at > 1 {
                let unread = self.rows[at..end]
                    .iter()
                    .filter(|r| self.messages[r.index].unread())
                    .count();
                self.thread_info.insert(
                    self.messages[self.rows[at].index].path.clone(),
                    (end - at, unread),
                );
            }
            at = end;
        }
        self.apply_query();
    }

    pub fn apply_query(&mut self) {
        let q = Query::parse(&self.query);
        self.shown = if q.is_empty() {
            // a folded conversation shows its first message only
            let mut head: Option<&PathBuf> = None;
            (0..self.rows.len())
                .filter(|&i| {
                    let r = self.rows[i];
                    if r.head {
                        head = Some(&self.messages[r.index].path);
                        true
                    } else {
                        !head.is_some_and(|h| self.folded.contains(h))
                    }
                })
                .collect()
        } else {
            (0..self.rows.len())
                .filter(|&i| {
                    let m = &self.messages[self.rows[i].index];
                    q.matches(m)
                })
                .collect()
        };
        // keep the selection if it is still shown, else the first
        let keep = self.selected.as_ref().is_some_and(|p| {
            self.shown
                .iter()
                .any(|&i| &self.messages[self.rows[i].index].path == p)
        });
        if !keep {
            self.selected = self
                .shown
                .first()
                .map(|&i| self.messages[self.rows[i].index].path.clone());
            self.opened = None;
        }
    }

    pub fn message_at(&self, shown: usize) -> Option<&Summary> {
        let i = *self.shown.get(shown)?;
        self.messages.get(self.rows.get(i)?.index)
    }

    pub fn depth_at(&self, shown: usize) -> usize {
        self.shown
            .get(shown)
            .and_then(|&i| self.rows.get(i))
            .map_or(0, |r| r.depth)
    }

    /// Where the selected message is in the list.
    pub fn position(&self) -> Option<usize> {
        let sel = self.selected.as_ref()?;
        (0..self.shown.len()).find(|&n| self.message_at(n).is_some_and(|m| &m.path == sel))
    }

    pub fn selected_summary(&self) -> Option<&Summary> {
        self.message_at(self.position()?)
    }

    /// Everyone to complete an address with: the address books, then
    /// the people the loaded mail is from.
    pub fn build_people(&mut self) {
        let mut people: Vec<Person> = Vec::new();
        if let Some(books) = &self.books {
            // from the index: no card is read
            for (_, name, address) in books.addresses() {
                people.push(Person {
                    name: if name.contains('@') {
                        String::new()
                    } else {
                        name
                    },
                    address,
                    contact: true,
                });
            }
        }
        people.sort_by_key(|p| p.name.to_lowercase());
        self.people = people;
    }

    /// People the mail in view is from or to, who are not in the books.
    pub fn people_from_mail(&self) -> Vec<Person> {
        // by address, ignoring case: each message is looked up, not compared
        // with everyone so far (it runs as an address is typed)
        let mut seen: std::collections::HashSet<String> = self
            .people
            .iter()
            .map(|p| p.address.to_ascii_lowercase())
            .collect();
        let mut out: Vec<Person> = Vec::new();
        for m in &self.messages {
            if m.from_address.is_empty() || !seen.insert(m.from_address.to_ascii_lowercase()) {
                continue;
            }
            out.push(Person {
                name: m.from_name.clone(),
                address: m.from_address.clone(),
                contact: false,
            });
        }
        out
    }

    /// Whether an address is in the address books.
    pub fn is_contact(&self, address: &str) -> bool {
        self.people
            .iter()
            .any(|p| p.contact && p.address.eq_ignore_ascii_case(address))
    }

    /// The best matches for what is typed so far.
    pub fn complete_address(&self, typed: &str, limit: usize) -> Vec<Person> {
        let t = typed.trim().to_lowercase();
        if t.is_empty() {
            return Vec::new();
        }
        let mut scored: Vec<(u8, usize, Person)> = Vec::new();
        let heard = self.people_from_mail();
        for (i, p) in self.people.iter().chain(&heard).enumerate() {
            let name = p.name.to_lowercase();
            let addr = p.address.to_lowercase();
            let rank = if addr.starts_with(&t) || name.starts_with(&t) {
                0
            } else if name.split_whitespace().any(|w| w.starts_with(&t))
                || addr.split(['@', '.', '-', '_']).any(|w| w.starts_with(&t))
            {
                1
            } else if name.contains(&t) || addr.contains(&t) {
                2
            } else {
                continue;
            };
            scored.push((rank * 2 + u8::from(!p.contact), i, p.clone()));
        }
        scored.sort_by_key(|(r, i, _)| (*r, *i));
        let mut out: Vec<Person> = Vec::new();
        for (_, _, p) in scored {
            if out
                .iter()
                .any(|o| o.address.eq_ignore_ascii_case(&p.address))
            {
                continue;
            }
            out.push(p);
            if out.len() >= limit {
                break;
            }
        }
        out
    }

    pub fn push_undo(&mut self, u: Undo) {
        self.undo.push(u);
        if self.undo.len() > 50 {
            self.undo.remove(0);
        }
    }
}

impl State {
    /// Messages were renamed (`(old, new, flags)`): follow them, in one go
    /// through the messages however many there are.
    pub fn renamed_all(&mut self, renames: Vec<(PathBuf, PathBuf, Flags)>) {
        let by_old: HashMap<PathBuf, (PathBuf, Flags)> = renames
            .into_iter()
            .map(|(old, new, flags)| (old, (new, flags)))
            .collect();
        for m in &mut self.messages {
            if let Some((new, flags)) = by_old.get(&m.path) {
                m.path = new.clone();
                m.flags = *flags;
                m.is_new = false;
            }
        }
        for (old, (new, _)) in &by_old {
            if self.picked.remove(old) {
                self.picked.insert(new.clone());
            }
            if self.selected.as_ref() == Some(old) {
                self.selected = Some(new.clone());
            }
        }
    }

    /// A message left the folder. Returns where it was in the list, and
    /// selects what is now there.
    pub fn removed(&mut self, path: &std::path::Path) -> Option<usize> {
        let pos =
            (0..self.shown.len()).find(|&n| self.message_at(n).is_some_and(|m| m.path == path));
        self.removed_all(&[path.to_owned()]);
        pos
    }

    /// Messages left the folder: laid out again once, not once for each.
    /// What was selected, if it went, becomes what is now in its place.
    pub fn removed_all(&mut self, paths: &[PathBuf]) {
        let gone: std::collections::HashSet<&PathBuf> = paths.iter().collect();
        for p in paths {
            self.picked.remove(p);
        }
        // where the selection was, less what went before it
        let at = self
            .selected
            .as_ref()
            .filter(|p| gone.contains(p))
            .and_then(|_| {
                let pos = self.position()?;
                let before = (0..pos)
                    .filter(|&n| self.message_at(n).is_some_and(|m| gone.contains(&m.path)))
                    .count();
                Some(pos - before)
            });
        let was_selected = at.is_some();
        self.messages.retain(|m| !gone.contains(&m.path));
        self.arrange();
        if was_selected {
            let n = self.shown.len();
            self.selected = at
                .filter(|_| n > 0)
                .map(|p| p.min(n - 1))
                .and_then(|p| self.message_at(p).map(|m| m.path.clone()));
            self.opened = None;
        }
    }
}

/// What the invitation in message `path` changes in the calendars under
/// `vdir` (if set, and the message has one): on the background pool, as it
/// checks the calendars' files against their index first.
pub fn invite_diffs(
    vdir: Option<&std::path::Path>,
    path: &std::path::Path,
) -> Vec<rical_core::diff::Diff> {
    let Some(root) = vdir else {
        return Vec::new();
    };
    let Ok(ics) = rical_maildir::read::calendar_text(path) else {
        return Vec::new();
    };
    let vdir = match rical_core::Vdir::open(root) {
        Ok(v) => v,
        Err(e) => {
            log::warn!("calendar {}: {e:#}", root.display());
            return Vec::new();
        }
    };
    vdir.diff_invite(&ics).unwrap_or_else(|e| {
        log::warn!("invitation: {e:#}");
        Vec::new()
    })
}

impl State {
    /// What a command acts on: the picked messages, else the selected one.
    pub fn targets(&self) -> Vec<PathBuf> {
        let picked: Vec<PathBuf> = self
            .messages
            .iter()
            .filter(|m| self.picked.contains(&m.path))
            .map(|m| m.path.clone())
            .collect();
        if !picked.is_empty() {
            return picked;
        }
        // a folded conversation is one thing: all of it
        match &self.selected {
            Some(p) if self.folded.contains(p) => self.thread_of(p),
            Some(p) => vec![p.clone()],
            None => Vec::new(),
        }
    }
}

impl State {
    /// Where a search tool leaves its results (symlinks, as mu makes them).
    pub fn search_dir() -> PathBuf {
        rical_ui::app::state_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("search")
            .join("results")
    }
}

/// What a unified list is called.
pub fn unified_title(role: Role) -> &'static str {
    match role {
        Role::Inbox => "All inboxes",
        Role::Drafts => "All drafts",
        Role::Sent => "All sent",
        Role::Archive => "All archives",
        Role::Junk => "All junk",
        Role::Trash => "All trash",
        Role::Other => "Everything",
    }
}

/// The folder a role has by default, in a new account.
fn default_name(role: Role) -> &'static str {
    match role {
        Role::Inbox => "INBOX",
        Role::Drafts => "Drafts",
        Role::Sent => "Sent",
        Role::Archive => "Archive",
        Role::Junk => "Junk",
        Role::Trash => "Trash",
        Role::Other => "Other",
    }
}

/// How the list is laid out, for laying it out away from the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub threaded: bool,
    pub sort: thread::SortKey,
    pub reverse: bool,
}

impl Layout {
    pub fn rows(&self, messages: &[Summary]) -> Vec<thread::Row> {
        if self.threaded {
            thread::threads_sorted(messages, self.sort, self.reverse)
        } else {
            thread::sorted(messages, self.sort, self.reverse)
        }
    }
}

/// One account: a top-level folder holding the folders of a mailbox.
#[derive(Debug, Clone)]
pub struct Account {
    pub name: String,
    /// Indexes into the state's folders.
    pub folders: Vec<usize>,
}

impl State {
    /// Whether the folders are in accounts (`work/INBOX`, `home/INBOX`…):
    /// at least two top-level names that are not folders themselves.
    pub fn grouped(&self) -> bool {
        self.accounts_raw().len() >= 2
    }

    /// The accounts: the first part of folder names that is not a folder
    /// itself. Each call looks at every folder once, so a caller going
    /// through the folders asks once, not for each (with hundreds of
    /// folders, that was seconds).
    pub(crate) fn accounts_raw(&self) -> std::collections::BTreeSet<String> {
        let names: std::collections::HashSet<&str> =
            self.folders.iter().map(|f| f.name.as_str()).collect();
        self.folders
            .iter()
            .filter_map(|f| f.name.split_once('/').map(|(a, _)| a))
            .filter(|a| !names.contains(a))
            .map(str::to_owned)
            .collect()
    }

    /// The account a folder name belongs to, when there are accounts.
    pub fn account_of(&self, name: &str) -> Option<String> {
        account_in(&self.accounts_raw(), name)
    }

    /// The accounts, with their folders in a useful order: inbox, drafts,
    /// sent, archive, junk, trash, then the rest by name.
    pub fn accounts(&self) -> Vec<Account> {
        let names = self.accounts_raw();
        // one account is no accounts: its folders are not grouped under it
        let grouped = names.len() >= 2;
        let mut by_name: std::collections::BTreeMap<String, Vec<usize>> =
            names.into_iter().map(|n| (n, Vec::new())).collect();
        for (i, f) in self.folders.iter().enumerate().filter(|_| grouped) {
            if let Some((a, _)) = f.name.split_once('/')
                && let Some(folders) = by_name.get_mut(a)
            {
                folders.push(i);
            }
        }
        by_name
            .into_iter()
            .map(|(name, mut folders)| {
                folders
                    .sort_by_key(|&i| (self.folders[i].role, self.folders[i].name.to_lowercase()));
                Account { name, folders }
            })
            .collect()
    }

    /// A folder's name without its account: `Inbox`, `[Gmail]/Drafts`.
    #[cfg(test)]
    pub fn short_name(&self, f: &Folder) -> String {
        match self.account_of(&f.name) {
            Some(a) => f.name[a.len() + 1..].to_owned(),
            None => f.name.clone(),
        }
    }

    /// The folders of a role, across accounts.
    pub fn with_role(&self, role: Role) -> Vec<&Folder> {
        self.folders.iter().filter(|f| f.role == role).collect()
    }

    /// Where a message moves to for `role` (archive, trash, junk): the folder
    /// of that kind in the message's own account.
    pub fn folder_for(&self, path: &std::path::Path, role: Role) -> PathBuf {
        let home = path.parent().and_then(std::path::Path::parent);
        let name = self
            .folders
            .iter()
            .find(|f| Some(f.path.as_path()) == home)
            .map(|f| f.name.clone());
        // worked out once: asking per folder is folders × folders
        let accounts = self.accounts_raw();
        let account = name.and_then(|n| account_in(&accounts, &n));
        let configured = (role == Role::Archive && account.is_none())
            .then(|| {
                self.opts
                    .archive
                    .as_deref()
                    .and_then(|d| self.find_folder(d))
            })
            .flatten();
        if let Some(f) = configured {
            return f.path.clone();
        }
        let found = self
            .folders
            .iter()
            .find(|f| f.role == role && account_in(&accounts, &f.name) == account);
        match (found, &account) {
            (Some(f), _) => f.path.clone(),
            (None, Some(a)) => self.root.join(a).join(default_name(role)),
            (None, None) => self.root.join(default_name(role)),
        }
    }
}

impl State {
    /// The messages of the conversation a message is in, first message first.
    pub fn thread_of(&self, path: &std::path::Path) -> Vec<PathBuf> {
        let Some(at) = self
            .rows
            .iter()
            .position(|r| self.messages[r.index].path == path)
        else {
            return vec![path.to_owned()];
        };
        let mut start = at;
        while start > 0 && !self.rows[start].head {
            start -= 1;
        }
        let mut end = start + 1;
        while end < self.rows.len() && !self.rows[end].head {
            end += 1;
        }
        self.rows[start..end]
            .iter()
            .map(|r| self.messages[r.index].path.clone())
            .collect()
    }

    /// Fold or open the conversation of the selected message. Returns what
    /// it is now (true: folded).
    pub fn fold_selected(&mut self, how: &str) -> Option<bool> {
        let sel = self.selected.clone()?;
        let head = self.thread_of(&sel).into_iter().next()?;
        if !self.thread_info.contains_key(&head) {
            return None;
        }
        let fold = match how {
            "open" => false,
            "close" => true,
            _ => !self.folded.contains(&head),
        };
        if fold {
            self.folded.insert(head.clone());
            // the one in front is the first of it now
            self.selected = Some(head);
        } else {
            self.folded.remove(&head);
        }
        self.apply_query();
        Some(fold)
    }

    /// Fold every conversation, or open them all.
    pub fn fold_all(&mut self, fold: bool) {
        self.folded = if fold {
            self.thread_info.keys().cloned().collect()
        } else {
            Default::default()
        };
        self.apply_query();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use rical_maildir::flags::Flags;

    fn tree(root: &std::path::Path) {
        for f in [
            "home/INBOX",
            "home/Archive",
            "work/INBOX",
            "work/Sent",
            "gmail/[Gmail]/Drafts",
            "gmail/INBOX",
        ] {
            for s in ["cur", "new", "tmp"] {
                std::fs::create_dir_all(root.join(f).join(s)).unwrap();
            }
        }
    }

    #[test]
    fn accounts_unified_and_each_messages_own_archive() {
        let d = tempfile::tempdir().unwrap();
        tree(d.path());
        let mut s = State::new(Options::default(), d.path().to_owned(), None);
        s.reload_messages();
        assert!(s.grouped());
        let names: Vec<String> = s.accounts().into_iter().map(|a| a.name).collect();
        assert_eq!(names, ["gmail", "home", "work"]);
        let work = &s.accounts()[2];
        let shown: Vec<String> = work
            .folders
            .iter()
            .map(|&i| s.short_name(&s.folders[i]))
            .collect();
        assert_eq!(shown, ["INBOX", "Sent"]);
        assert_eq!(s.with_role(Role::Inbox).len(), 3);

        // a message in work/INBOX archives to work's Archive (made if needed),
        // one in home/INBOX to home's
        let w = store::deliver(
            &d.path().join("work/INBOX"),
            b"Subject: x\n\nx\n",
            Flags::default(),
            true,
        )
        .unwrap();
        let h = store::deliver(
            &d.path().join("home/INBOX"),
            b"Subject: x\n\nx\n",
            Flags::default(),
            true,
        )
        .unwrap();
        assert_eq!(
            s.folder_for(&w, Role::Archive),
            d.path().join("work/Archive")
        );
        assert_eq!(
            s.folder_for(&h, Role::Archive),
            d.path().join("home/Archive")
        );
        assert_eq!(s.folder_for(&w, Role::Trash), d.path().join("work/Trash"));
    }

    #[test]
    fn a_single_account_stays_flat() {
        let d = tempfile::tempdir().unwrap();
        for f in ["INBOX", "Sent"] {
            for s in ["cur", "new", "tmp"] {
                std::fs::create_dir_all(d.path().join(f).join(s)).unwrap();
            }
        }
        let mut s = State::new(Options::default(), d.path().to_owned(), None);
        s.reload_messages();
        assert!(!s.grouped());
        assert_eq!(s.account_of("INBOX"), None);
    }
}

#[cfg(test)]
mod conversation_tests {
    use super::*;

    fn deliver(root: &std::path::Path, id: &str, reply_to: Option<&str>, date: &str) -> PathBuf {
        let mut raw = format!(
            "From: a@x\nSubject: {}{id}\nDate: {date}\nMessage-ID: <{id}@x>\n",
            if reply_to.is_some() { "Re: " } else { "" }
        );
        if let Some(r) = reply_to {
            raw += &format!("In-Reply-To: <{r}@x>\n");
        }
        raw += "\nbody\n";
        store::deliver(
            &root.join("INBOX"),
            raw.as_bytes(),
            rical_maildir::flags::Flags {
                seen: true,
                ..Default::default()
            },
            false,
        )
        .unwrap()
    }

    #[test]
    fn folding_hides_replies_and_acts_on_the_whole_conversation() {
        let d = tempfile::tempdir().unwrap();
        let head = deliver(d.path(), "a", None, "Thu, 5 Nov 2026 10:00:00 +0000");
        let r1 = deliver(d.path(), "b", Some("a"), "Thu, 5 Nov 2026 11:00:00 +0000");
        let r2 = deliver(d.path(), "c", Some("b"), "Thu, 5 Nov 2026 12:00:00 +0000");
        let other = deliver(d.path(), "z", None, "Wed, 4 Nov 2026 09:00:00 +0000");
        let mut s = State::new(Options::default(), d.path().to_owned(), None);
        s.reload_messages();
        assert_eq!(s.shown.len(), 4);
        s.selected = Some(s.thread_of(&r1)[0].clone());
        assert_eq!(s.fold_selected("toggle"), Some(true));
        // the conversation shows as its first message
        assert_eq!(s.shown.len(), 2);
        assert_eq!(s.selected.as_deref(), Some(head.as_path()));
        assert_eq!(s.thread_info[&head].0, 3);
        // acting on it acts on all three
        let mut t = s.targets();
        t.sort();
        let mut want = vec![head.clone(), r1.clone(), r2.clone()];
        want.sort();
        assert_eq!(t, want);
        // a message not in a conversation cannot be folded
        s.selected = Some(other);
        assert_eq!(s.fold_selected("toggle"), None);
        s.fold_all(false);
        assert_eq!(s.shown.len(), 4);
    }

    #[test]
    fn sorting_changes_the_order_and_keeps_conversations_together() {
        let d = tempfile::tempdir().unwrap();
        deliver(d.path(), "a", None, "Thu, 5 Nov 2026 10:00:00 +0000");
        deliver(d.path(), "b", Some("a"), "Thu, 5 Nov 2026 11:00:00 +0000");
        deliver(d.path(), "z", None, "Wed, 4 Nov 2026 09:00:00 +0000");
        let mut s = State::new(Options::default(), d.path().to_owned(), None);
        s.reload_messages();
        let subjects = |s: &State| -> Vec<String> {
            (0..s.shown.len())
                .map(|n| s.message_at(n).unwrap().subject.clone())
                .collect()
        };
        assert_eq!(subjects(&s), ["a", "Re: b", "z"]);
        s.sort = rical_maildir::thread::SortKey::Subject;
        s.sort_reverse = true;
        s.arrange();
        assert_eq!(subjects(&s), ["z", "a", "Re: b"]);
    }
}

/// An address you send from, and the account it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub mailbox: Mailbox,
    pub account: Option<String>,
}

impl Identity {
    /// As the From chooser shows it.
    pub fn label(&self) -> String {
        match &self.account {
            Some(a) => format!("{} · {a}", self.mailbox.display()),
            None => self.mailbox.display(),
        }
    }
}

impl State {
    /// Every address you send from: each account's, then the rest of `me`.
    pub fn identities(&self) -> Vec<Identity> {
        let mut out: Vec<Identity> = Vec::new();
        for (account, list) in &self.opts.accounts {
            for m in list {
                out.push(Identity {
                    mailbox: m.clone(),
                    account: Some(account.clone()),
                });
            }
        }
        for m in &self.opts.me {
            if !out
                .iter()
                .any(|i| i.mailbox.address.eq_ignore_ascii_case(&m.address))
            {
                out.push(Identity {
                    mailbox: m.clone(),
                    account: None,
                });
            }
        }
        out
    }

    /// Every address you send from, the message's own account first, so a
    /// reply falls back to that account when none was written to.
    pub fn mailboxes_for(&self, path: &std::path::Path) -> Vec<Mailbox> {
        let account = self.account_of_path(path);
        let mut ids = self.identities();
        ids.sort_by_key(|i| i.account.is_none() || i.account != account);
        ids.into_iter().map(|i| i.mailbox).collect()
    }

    /// The account of the folder in front, if it is in one.
    pub fn current_account(&self) -> Option<String> {
        self.folder().and_then(|f| self.account_of(&f.name))
    }

    /// The account a message is in, by its file.
    pub fn account_of_path(&self, path: &std::path::Path) -> Option<String> {
        let home = path.parent().and_then(std::path::Path::parent)?;
        let f = self.folders.iter().find(|f| f.path == home)?;
        self.account_of(&f.name)
    }

    /// Where a draft is kept: the account's Drafts, else the usual one.
    pub fn drafts_for(&self, account: Option<&str>) -> PathBuf {
        let accounts = self.accounts_raw();
        account
            .and_then(|a| {
                self.folders.iter().find(|f| {
                    f.role == Role::Drafts && account_in(&accounts, &f.name).as_deref() == Some(a)
                })
            })
            .map_or_else(|| self.drafts_folder(), |f| f.path.clone())
    }

    /// Where the copy of sent mail goes for an account, when it has a Sent.
    pub fn sent_for(&self, account: Option<&str>) -> Option<PathBuf> {
        let a = account?;
        let accounts = self.accounts_raw();
        self.folders
            .iter()
            .find(|f| f.role == Role::Sent && account_in(&accounts, &f.name).as_deref() == Some(a))
            .map(|f| f.path.clone())
    }
}

/// The account a folder name belongs to, among these (none when there is
/// only one).
pub fn account_in(accounts: &std::collections::BTreeSet<String>, name: &str) -> Option<String> {
    if accounts.len() < 2 {
        return None;
    }
    let a = name.split_once('/')?.0;
    accounts.contains(a).then(|| a.to_owned())
}

impl State {
    /// Keep only these of what is shown (what a search inside the messages
    /// found, after the headers matched).
    pub fn restrict_shown(&mut self, keep: &std::collections::HashSet<PathBuf>) {
        let rows = &self.rows;
        let messages = &self.messages;
        self.shown
            .retain(|&i| keep.contains(&messages[rows[i].index].path));
        if !self.selected.as_ref().is_some_and(|p| keep.contains(p)) {
            self.selected = self
                .shown
                .first()
                .map(|&i| self.messages[self.rows[i].index].path.clone());
            self.opened = None;
        }
    }
}

/// Where the messages answered to all are kept, one Message-ID a line.
fn replied_all_file() -> Option<PathBuf> {
    // tests keep away from the real one
    if cfg!(test) {
        return None;
    }
    Some(rical_ui::app::state_dir()?.join("replied-all"))
}

/// A Message-ID as kept: without its angle brackets.
pub fn bare_id(id: &str) -> &str {
    id.trim().trim_start_matches('<').trim_end_matches('>')
}

fn load_replied_all() -> std::collections::HashSet<String> {
    replied_all_file()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .map(|t| {
            t.lines()
                .map(bare_id)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

impl State {
    /// The message with this Message-ID was answered to all.
    pub fn replied_to_all(&mut self, id: &str) {
        let id = bare_id(id).to_owned();
        if id.is_empty() || !self.replied_all.insert(id.clone()) {
            return;
        }
        let Some(file) = replied_all_file() else {
            return;
        };
        let kept = (|| {
            use std::io::Write as _;
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&file)?;
            writeln!(f, "{id}")
        })();
        if let Err(e) = kept {
            log::warn!("could not keep that {id} was answered to all: {e}");
        }
    }

    /// Whether a message was answered to all.
    pub fn was_replied_all(&self, m: &Summary) -> bool {
        m.flags.replied
            && m.message_id
                .as_deref()
                .is_some_and(|id| self.replied_all.contains(bare_id(id)))
    }
}
