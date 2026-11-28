//! What takes up the space in a mailbox: sums of messages and bytes, cut
//! by folder, sender, age, size and more, answered from the header index
//! (see [`crate::cache`]) with SQL, so a mailbox of tens of thousands of
//! messages answers at once. Nothing here changes a message; the index is
//! a cache, and [`scan`] is what fills it for folders never opened.

use std::{
    collections::HashSet,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use rical_index::rusqlite::{self, params_from_iter, types::Value};

use crate::{cache, store::Folder};

/// Which of the messages to look at. Every part that is set must hold.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// Only these folders (by their paths); `None` is all of them.
    pub folders: Option<Vec<PathBuf>>,
    /// Never these folders.
    pub exclude: Vec<PathBuf>,
    /// The sender's address, any case.
    pub sender: Option<String>,
    /// The sender's domain, any case.
    pub domain: Option<String>,
    /// Dated before this (seconds since the epoch).
    pub before: Option<i64>,
    /// Dated at or after this.
    pub since: Option<i64>,
    /// At least this many bytes.
    pub larger: Option<u64>,
    /// Less than this many bytes.
    pub smaller: Option<u64>,
    pub attachments: Option<bool>,
    pub unread: Option<bool>,
    pub flagged: Option<bool>,
    pub answered: Option<bool>,
    /// Came through this mailing list (its List-Id); empty is none.
    pub list: Option<String>,
    /// Sent in bulk (a list, an unsubscribe link, a machine) or not.
    pub bulk: Option<bool>,
    /// Has an attachment of this kind (see [`kind_of`]); only known of the
    /// big messages [`analyse`] has looked inside.
    pub kind: Option<String>,
    /// Only messages whose Message-ID is also in another place.
    pub duplicates: bool,
}

impl Filter {
    pub fn is_empty(&self) -> bool {
        *self == Filter::default()
    }
}

/// A way of cutting the messages into groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slice {
    Folder,
    Sender,
    Domain,
    /// By the year it is dated.
    Year,
    /// How long ago: a month, three, a year, three, older.
    Age,
    /// Size bands: small to over 10 MB.
    Size,
    Attachments,
    /// The mailing list it came through.
    List,
    /// What kind of files are attached (of the big messages looked inside).
    Type,
    /// Flagged, unread, answered, or just read.
    State,
    /// Ready-made ways of picking what is probably not needed.
    Ideas,
}

impl Slice {
    pub const ALL: [Slice; 11] = [
        Slice::Folder,
        Slice::Sender,
        Slice::Domain,
        Slice::List,
        Slice::Year,
        Slice::Age,
        Slice::Size,
        Slice::Attachments,
        Slice::Type,
        Slice::State,
        Slice::Ideas,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Slice::Folder => "folder",
            Slice::Sender => "sender",
            Slice::Domain => "domain",
            Slice::Year => "year",
            Slice::Age => "age",
            Slice::Size => "size",
            Slice::Attachments => "attachments",
            Slice::List => "list",
            Slice::Type => "type",
            Slice::Ideas => "ideas",
            Slice::State => "state",
        }
    }

    pub fn parse(s: &str) -> Option<Slice> {
        Slice::ALL.into_iter().find(|v| v.name() == s)
    }

    /// Whether its rows read best in order of their key, not of size.
    pub fn ordered(self) -> bool {
        matches!(self, Slice::Year | Slice::Age | Slice::Size)
    }
}

/// The size bands, in bytes: each message falls in the first it is under.
pub const SIZE_BANDS: [(u64, &str); 4] = [
    (10 * 1024, "under 10 KB"),
    (100 * 1024, "10–100 KB"),
    (1024 * 1024, "100 KB–1 MB"),
    (10 * 1024 * 1024, "1–10 MB"),
];
const OVER: &str = "over 10 MB";

const DAY: i64 = 86_400;
/// The age bands, as days: a message falls in the first it is within.
pub const AGE_BANDS: [(i64, &str); 4] = [
    (30, "last month"),
    (91, "1–3 months"),
    (365, "3–12 months"),
    (3 * 365, "1–3 years"),
];
const OLDER: &str = "over 3 years";

/// One group of a breakdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// What a filter would take to pick the group (the sender, a folder's
    /// path, a year, a band's number…).
    pub key: String,
    /// What to show for it.
    pub label: String,
    pub messages: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Breakdown {
    pub rows: Vec<Row>,
    /// Of everything the filter picks, not only the rows.
    pub messages: u64,
    pub bytes: u64,
    /// Groups left out for the limit.
    pub more: usize,
}

/// The messages of a [`Filter`], one each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    pub folder: PathBuf,
    pub size: u64,
    pub date: i64,
    pub from: String,
    pub subject: String,
    pub flagged: bool,
    pub unread: bool,
}
/// A copy that is not needed, and the copy of the same message that stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extra {
    pub copy: Found,
    pub keeper: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Biggest,
    Oldest,
    Newest,
}

/// `WHERE` for a filter, and what its `?`s stand for.
fn clause(f: &Filter) -> (String, Vec<Value>) {
    let mut sql: Vec<String> = Vec::new();
    let mut args: Vec<Value> = Vec::new();
    let mut folders = |col: &str, list: &[PathBuf], not: bool, sql: &mut Vec<String>| {
        let marks = vec!["?"; list.len().max(1)].join(",");
        let neg = if not { "NOT " } else { "" };
        if list.is_empty() {
            // nothing listed: an `IN ()` that picks nothing, or `NOT IN ()` all
            sql.push(if not { "1".into() } else { "0".into() });
            return;
        }
        sql.push(format!("{col} {neg}IN ({marks})"));
        for p in list {
            args.push(Value::Blob(p.as_os_str().as_bytes().to_vec()));
        }
    };
    if let Some(list) = &f.folders {
        folders("folder", list, false, &mut sql);
    }
    if !f.exclude.is_empty() {
        folders("folder", &f.exclude, true, &mut sql);
    }
    if let Some(s) = &f.sender {
        sql.push("lower(from_address) = ?".into());
        args.push(Value::Text(s.to_lowercase()));
    }
    if let Some(d) = &f.domain {
        sql.push("lower(substr(from_address, instr(from_address, '@') + 1)) = ?".into());
        args.push(Value::Text(d.to_lowercase()));
    }
    if let Some(t) = f.before {
        sql.push("date < ?".into());
        args.push(Value::Integer(t));
    }
    if let Some(t) = f.since {
        sql.push("date >= ?".into());
        args.push(Value::Integer(t));
    }
    if let Some(n) = f.larger {
        sql.push("size >= ?".into());
        args.push(Value::Integer(n as i64));
    }
    if let Some(n) = f.smaller {
        sql.push("size < ?".into());
        args.push(Value::Integer(n as i64));
    }
    if let Some(a) = f.attachments {
        sql.push("attachments = ?".into());
        args.push(Value::Integer(a.into()));
    }
    if let Some(u) = f.unread {
        sql.push("unread = ?".into());
        args.push(Value::Integer(u.into()));
    }
    if let Some(l) = &f.list {
        sql.push("list_id = ?".into());
        args.push(Value::Text(l.to_lowercase()));
    }
    if let Some(b) = f.bulk {
        sql.push("bulk = ?".into());
        args.push(Value::Integer(b.into()));
    }
    if let Some(k) = &f.kind {
        sql.push(
            "EXISTS (SELECT 1 FROM parts WHERE pfolder = folder AND pname = name AND kind = ?)"
                .into(),
        );
        args.push(Value::Text(k.clone()));
    }
    for (want, letter) in [(f.flagged, 'F'), (f.answered, 'R')] {
        if let Some(on) = want {
            sql.push(format!(
                "{}({FLAGS}) LIKE '%{letter}%'",
                if on { "" } else { "NOT " }
            ));
        }
    }
    if f.duplicates {
        sql.push(
            "message_id IN (SELECT message_id FROM messages WHERE message_id IS NOT NULL \
             GROUP BY message_id HAVING count(*) > 1)"
                .into(),
        );
    }
    if sql.is_empty() {
        (String::new(), args)
    } else {
        (format!("WHERE {}", sql.join(" AND ")), args)
    }
}

/// The flag letters in a message's file name (`name:2,FS`).
const FLAGS: &str =
    "CASE WHEN instr(file, ':2,') > 0 THEN substr(file, instr(file, ':2,') + 3) ELSE '' END";

/// The SQL for what a slice groups by (a key, sortable for the ordered
/// ones). `now` is for ages.
fn key_sql(slice: Slice, now: i64) -> (String, Vec<Value>) {
    match slice {
        Slice::Folder => ("folder".into(), vec![]),
        Slice::Sender => ("lower(from_address)".into(), vec![]),
        Slice::Domain => (
            "lower(substr(from_address, instr(from_address, '@') + 1))".into(),
            vec![],
        ),
        Slice::Year => ("strftime('%Y', date, 'unixepoch')".into(), vec![]),
        Slice::Age => {
            let mut whens = String::new();
            let mut args = Vec::new();
            for (i, (days, _)) in AGE_BANDS.iter().enumerate() {
                whens += &format!("WHEN date >= ? THEN {i} ");
                args.push(Value::Integer(now - days * DAY));
            }
            (format!("CASE {whens}ELSE {} END", AGE_BANDS.len()), args)
        }
        Slice::Size => {
            let mut whens = String::new();
            let mut args = Vec::new();
            for (i, (bytes, _)) in SIZE_BANDS.iter().enumerate() {
                whens += &format!("WHEN size < ? THEN {i} ");
                args.push(Value::Integer(*bytes as i64));
            }
            (format!("CASE {whens}ELSE {} END", SIZE_BANDS.len()), args)
        }
        Slice::Attachments => ("attachments".into(), vec![]),
        Slice::List => ("list_id".into(), vec![]),
        Slice::Type => ("kind".into(), vec![]),
        Slice::Ideas => ("0".into(), vec![]),
        Slice::State => (
            format!(
                "CASE WHEN ({FLAGS}) LIKE '%F%' THEN 0 WHEN unread = 1 THEN 1 \
                 WHEN ({FLAGS}) LIKE '%R%' THEN 2 ELSE 3 END"
            ),
            vec![],
        ),
    }
}

fn label(slice: Slice, key: &str) -> String {
    let nth = |n: &str| n.parse::<usize>().unwrap_or(usize::MAX);
    match slice {
        Slice::Size => SIZE_BANDS
            .get(nth(key))
            .map_or(OVER, |(_, l)| l)
            .to_string(),
        Slice::Age => AGE_BANDS
            .get(nth(key))
            .map_or(OLDER, |(_, l)| l)
            .to_string(),
        Slice::Attachments => if key == "1" {
            "with attachments"
        } else {
            "without"
        }
        .into(),
        Slice::State => ["flagged", "unread", "answered", "read"]
            .get(nth(key))
            .unwrap_or(&"read")
            .to_string(),
        Slice::Sender | Slice::Domain if key.is_empty() => "(unknown)".into(),
        Slice::List if key.is_empty() => "(not a list)".into(),
        Slice::Type => kind_label(key).into(),
        Slice::Ideas => IDEAS
            .iter()
            .find(|(k, _)| *k == key)
            .map_or(key, |(_, l)| l)
            .to_owned(),
        _ => key.to_owned(),
    }
}

/// The bounds of a band of `slice`'s as a filter piece, so that a row can be
/// drilled into: `key` is a [`Row::key`].
pub fn narrow(f: &Filter, slice: Slice, key: &str, now: i64) -> Filter {
    let mut f = f.clone();
    let n = key.parse::<usize>().unwrap_or(usize::MAX);
    match slice {
        Slice::Folder => f.folders = Some(vec![PathBuf::from(key)]),
        Slice::Sender => f.sender = Some(key.to_owned()),
        Slice::Domain => f.domain = Some(key.to_owned()),
        Slice::Year => {
            use chrono::{TimeZone as _, Utc};
            if let Ok(y) = key.parse::<i32>() {
                let at = |y| {
                    Utc.with_ymd_and_hms(y, 1, 1, 0, 0, 0)
                        .single()
                        .map(|d| d.timestamp())
                };
                f.since = at(y);
                f.before = at(y + 1);
            }
        }
        Slice::Age => {
            f.since = AGE_BANDS.get(n).map(|(d, _)| now - d * DAY);
            f.before = n
                .checked_sub(1)
                .and_then(|p| AGE_BANDS.get(p))
                .map(|(d, _)| now - d * DAY);
        }
        Slice::Size => {
            f.smaller = SIZE_BANDS.get(n).map(|(b, _)| *b);
            f.larger = n
                .checked_sub(1)
                .and_then(|p| SIZE_BANDS.get(p))
                .map(|(b, _)| *b);
        }
        Slice::Attachments => f.attachments = Some(key == "1"),
        Slice::List => f.list = Some(key.to_owned()),
        Slice::Type => f.kind = Some(key.to_owned()),
        Slice::Ideas => return idea_filter(&f, key, now),
        Slice::State => match n {
            0 => f.flagged = Some(true),
            1 => {
                f.flagged = Some(false);
                f.unread = Some(true);
            }
            2 => {
                f.flagged = Some(false);
                f.unread = Some(false);
                f.answered = Some(true);
            }
            _ => {
                f.flagged = Some(false);
                f.unread = Some(false);
                f.answered = Some(false);
            }
        },
    }
    f
}

fn path_key(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The totals and the biggest groups of `slice` among the messages `f` picks
/// in the index kept in `dir`, at most `limit` rows. `now` fixes what
/// "a month ago" is.
pub fn breakdown(dir: &Path, f: &Filter, slice: Slice, now: i64, limit: usize) -> Breakdown {
    let index = cache::open_index(dir);
    let conn = index.conn();
    let (wh, wargs) = clause(f);
    let totals = conn
        .query_row(
            &format!("SELECT count(*), coalesce(sum(size), 0) FROM messages {wh}"),
            params_from_iter(wargs.iter()),
            |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)),
        )
        .unwrap_or_default();
    if slice == Slice::Ideas {
        let mut rows: Vec<Row> = Vec::new();
        for (key, label) in IDEAS {
            let (wh, args) = clause(&idea_filter(f, key, now));
            let (n, b) = conn
                .query_row(
                    &format!("SELECT count(*), coalesce(sum(size), 0) FROM messages {wh}"),
                    params_from_iter(args.iter()),
                    |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)),
                )
                .unwrap_or_default();
            if n > 0 {
                rows.push(Row {
                    key: key.to_owned(),
                    label: label.to_owned(),
                    messages: n,
                    bytes: b,
                });
            }
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.bytes));
        return Breakdown {
            rows,
            messages: totals.0,
            bytes: totals.1,
            more: 0,
        };
    }
    let (key, kargs) = key_sql(slice, now);
    // `k` is a number for the banded slices, text or a blob otherwise
    let (from, bytes) = if slice == Slice::Type {
        (
            "messages JOIN parts ON pfolder = folder AND pname = name",
            "pbytes",
        )
    } else {
        ("messages", "size")
    };
    let order = if slice.ordered() {
        "k".to_owned()
    } else {
        format!("sum({bytes}) DESC, k")
    };
    let sql = format!(
        "SELECT {key} AS k, count(*), coalesce(sum({bytes}), 0) FROM {from} {wh} GROUP BY k ORDER BY {order}"
    );
    let args: Vec<Value> = kargs.into_iter().chain(wargs).collect();
    let all = conn
        .prepare(&sql)
        .and_then(|mut st| {
            st.query_map(params_from_iter(args.iter()), |r| {
                let key = match r.get_ref(0)? {
                    rusqlite::types::ValueRef::Blob(b) => path_key(b.to_vec()),
                    rusqlite::types::ValueRef::Integer(n) => n.to_string(),
                    rusqlite::types::ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
                    _ => String::new(),
                };
                Ok(Row {
                    label: label(slice, &key),
                    key,
                    messages: r.get::<_, i64>(1)? as u64,
                    bytes: r.get::<_, i64>(2)? as u64,
                })
            })?
            .collect::<Result<Vec<_>, _>>()
        })
        .unwrap_or_else(|e| {
            log::warn!("could not total the mailbox: {e}");
            Vec::new()
        });
    let more = all.len().saturating_sub(limit);
    Breakdown {
        rows: all.into_iter().take(limit).collect(),
        messages: totals.0,
        bytes: totals.1,
        more,
    }
}

/// The messages `f` picks, in `order`, at most `limit`.
pub fn messages(dir: &Path, f: &Filter, order: Order, limit: usize) -> Vec<Found> {
    let index = cache::open_index(dir);
    let conn = index.conn();
    let (wh, args) = clause(f);
    let by = match order {
        Order::Biggest => "size DESC",
        Order::Oldest => "date ASC",
        Order::Newest => "date DESC",
    };
    let sql = format!(
        "SELECT folder, sub, file, size, date, from_name, from_address, subject, unread, \
         ({FLAGS}) LIKE '%F%' FROM messages {wh} ORDER BY {by}, folder, name LIMIT {limit}"
    );
    conn.prepare(&sql)
        .and_then(|mut st| {
            st.query_map(params_from_iter(args.iter()), |r| {
                let folder = rical_index::path(r.get::<_, Vec<u8>>(0)?);
                let sub: String = r.get(1)?;
                let file: String = r.get(2)?;
                let from_name: String = r.get(5)?;
                let from_address: String = r.get(6)?;
                Ok(Found {
                    path: folder.join(sub).join(file),
                    folder,
                    size: r.get::<_, i64>(3)? as u64,
                    date: r.get(4)?,
                    from: if from_name.is_empty() {
                        from_address
                    } else {
                        from_name
                    },
                    subject: r.get(7)?,
                    unread: r.get::<_, i64>(8)? != 0,
                    flagged: r.get::<_, i64>(9)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()
        })
        .unwrap_or_else(|e| {
            log::warn!("could not list the mailbox: {e}");
            Vec::new()
        })
}

/// How much a copy in this folder is the one to keep: lower is better.
/// Gmail's All Mail holds the message itself (the other folders are its
/// labels), then the inbox and archives, and Sent last.
fn keep_rank(folder: &Path) -> u8 {
    let name = folder.to_string_lossy().to_lowercase();
    let last = name.rsplit('/').next().unwrap_or("");
    if last.contains("all mail") {
        0
    } else if last == "inbox" {
        1
    } else if last.contains("sent") {
        4
    } else if last.contains("archive") {
        2
    } else {
        3
    }
}

/// The copies that are not needed: of each message that is in more than one
/// place in the same account (`account` says which a folder is in), with the same
/// Message-ID and size, every copy but the one to keep (see [`keep_rank`];
/// a flagged copy before an unflagged one, then the oldest). Folders in
/// `f.exclude` take no part: a copy there is not one to keep nor to remove.
/// Of those, the ones the rest of `f` picks, oldest first, each with the
/// copy that is kept.
pub fn extras(dir: &Path, account: &dyn Fn(&Path) -> String, f: &Filter) -> Vec<Extra> {
    use std::collections::HashMap;
    let all = Filter {
        exclude: f.exclude.clone(),
        duplicates: true,
        ..Filter::default()
    };
    let index = cache::open_index(dir);
    let (wh, args) = clause(&all);
    let sql = format!(
        "SELECT folder, sub, file, size, date, message_id, ({FLAGS}) LIKE '%F%' \
         FROM messages {wh} ORDER BY folder, name"
    );
    type Copy = (PathBuf, PathBuf, i64, i64, bool); // folder, path, size, date, flagged
    let mut groups: HashMap<(String, String, i64), Vec<Copy>> = HashMap::new();
    {
        let conn = index.conn();
        let rows = conn.prepare(&sql).and_then(|mut st| {
            st.query_map(params_from_iter(args.iter()), |r| {
                let folder = rical_index::path(r.get::<_, Vec<u8>>(0)?);
                let (sub, file): (String, String) = (r.get(1)?, r.get(2)?);
                let account = account(&folder);
                let size: i64 = r.get(3)?;
                Ok((
                    (account, r.get::<_, String>(5)?, size),
                    (
                        folder.clone(),
                        folder.join(sub).join(file),
                        size,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(6)? != 0,
                    ),
                ))
            })?
            .collect::<Result<Vec<_>, _>>()
        });
        for (key, copy) in rows.unwrap_or_default() {
            groups.entry(key).or_default().push(copy);
        }
    }
    let mut remove: HashMap<PathBuf, PathBuf> = HashMap::new();
    for copies in groups.values_mut() {
        if copies.len() < 2 {
            continue;
        }
        copies.sort_by(|a, b| {
            keep_rank(&a.0)
                .cmp(&keep_rank(&b.0))
                .then(b.4.cmp(&a.4))
                .then(a.3.cmp(&b.3))
                .then(a.1.cmp(&b.1))
        });
        let keeper = copies[0].1.clone();
        remove.extend(copies.iter().skip(1).map(|c| (c.1.clone(), keeper.clone())));
    }
    let rest = Filter {
        duplicates: false,
        ..f.clone()
    };
    messages(dir, &rest, Order::Oldest, usize::MAX >> 1)
        .into_iter()
        .filter_map(|copy| {
            let keeper = remove.get(&copy.path)?.clone();
            Some(Extra { copy, keeper })
        })
        .collect()
}

/// Ready-made ways of picking what is probably not needed, as
/// (key, what it picks). Each narrows what is picked now.
pub const IDEAS: [(&str, &str); 6] = [
    (
        "bulk-unanswered",
        "Bulk mail over a year old that you never answered",
    ),
    ("bulk-unread", "Unread bulk mail over three months old"),
    ("big-attachments", "Messages with attachments over 5 MB"),
    ("big-old", "Messages over 1 MB and over two years old"),
    ("old-read", "Read, unflagged mail over five years old"),
    ("lists", "Everything that came through a mailing list"),
];

/// `base` narrowed by one of the [`IDEAS`].
pub fn idea_filter(base: &Filter, key: &str, now: i64) -> Filter {
    let mut f = base.clone();
    let years = |n: i64| now - n * 365 * DAY;
    match key {
        "bulk-unanswered" => {
            f.bulk = Some(true);
            f.answered = Some(false);
            f.before = Some(years(1));
        }
        "bulk-unread" => {
            f.bulk = Some(true);
            f.unread = Some(true);
            f.before = Some(now - 91 * DAY);
        }
        "big-attachments" => {
            f.attachments = Some(true);
            f.larger = Some(5 << 20);
        }
        "big-old" => {
            f.larger = Some(1 << 20);
            f.before = Some(years(2));
        }
        "old-read" => {
            f.unread = Some(false);
            f.flagged = Some(false);
            f.before = Some(years(5));
        }
        "lists" => f.bulk = Some(true),
        _ => {}
    }
    f
}

/// What kind of file an attachment is, from its type and its name.
pub fn kind_of(mime: &str, filename: &str) -> &'static str {
    let mime = mime.to_lowercase();
    let ext = filename
        .rsplit_once('.')
        .map(|(_, e)| e.to_lowercase())
        .unwrap_or_default();
    match (mime.as_str(), ext.as_str()) {
        (m, _) if m.starts_with("image/") => "image",
        (m, _) if m.starts_with("video/") => "video",
        (m, _) if m.starts_with("audio/") => "audio",
        ("application/pdf", _) | (_, "pdf") => "pdf",
        ("message/rfc822", _) | (_, "eml") => "message",
        ("text/calendar", _) | (_, "ics") => "calendar",
        (_, "doc" | "docx" | "odt" | "rtf" | "pages") => "document",
        (_, "xls" | "xlsx" | "ods" | "csv" | "numbers") => "spreadsheet",
        (_, "ppt" | "pptx" | "odp" | "key") => "presentation",
        (_, "jpg" | "jpeg" | "png" | "gif" | "heic" | "bmp" | "tif" | "tiff" | "webp") => "image",
        (_, "mp4" | "mov" | "avi" | "mkv" | "wmv") => "video",
        (_, "mp3" | "wav" | "m4a" | "flac") => "audio",
        (_, "zip" | "gz" | "tgz" | "7z" | "rar" | "tar" | "bz2") => "archive",
        (m, _) if m.contains("zip") || m.contains("compressed") || m.contains("tar") => "archive",
        (m, _) if m.contains("word") => "document",
        (m, _) if m.contains("excel") || m.contains("spreadsheet") => "spreadsheet",
        (m, _) if m.contains("powerpoint") || m.contains("presentation") => "presentation",
        _ => "other",
    }
}

/// A kind as a heading: "image" is "Images".
pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        "image" => "Images",
        "video" => "Video",
        "audio" => "Audio",
        "pdf" => "PDFs",
        "message" => "Forwarded messages",
        "calendar" => "Calendar files",
        "document" => "Documents",
        "spreadsheet" => "Spreadsheets",
        "presentation" => "Presentations",
        "archive" => "Archives",
        _ => "Other files",
    }
}

/// Messages at least this big are looked inside for their attachments:
/// smaller ones are too small to matter, and a list that reads every message
/// in full would read the whole mailbox.
pub const ANALYSE_FROM: i64 = 256 * 1024;

/// How many big messages have not been looked inside yet.
pub fn pending_analysis(dir: &Path) -> usize {
    let index = cache::open_index(dir);
    let conn = index.conn();
    conn.query_row(
        "SELECT count(*) FROM messages WHERE size >= ?1 AND NOT EXISTS \
         (SELECT 1 FROM analysed WHERE afolder = folder AND aname = name)",
        [ANALYSE_FROM],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(0) as usize
}

/// Look inside the big messages not looked inside yet, for the size and
/// kind of each attachment, and keep that in the index. `progress` is told
/// (done, total) after each batch, and stops it by returning false.
pub fn analyse(dir: &Path, mut progress: impl FnMut(usize, usize) -> bool) {
    let index = cache::open_index(dir);
    let todo: Vec<(Vec<u8>, String, PathBuf)> = {
        let conn = index.conn();
        // what went from the mailbox goes from here too
        let _ = conn.execute_batch(
            "DELETE FROM parts WHERE NOT EXISTS (SELECT 1 FROM messages WHERE folder = pfolder AND name = pname);
             DELETE FROM analysed WHERE NOT EXISTS (SELECT 1 FROM messages WHERE folder = afolder AND name = aname);",
        );
        conn.prepare(
            "SELECT folder, name, sub, file FROM messages WHERE size >= ?1 AND NOT EXISTS \
             (SELECT 1 FROM analysed WHERE afolder = folder AND aname = name) ORDER BY size DESC",
        )
        .and_then(|mut st| {
            st.query_map([ANALYSE_FROM], |r| {
                let folder: Vec<u8> = r.get(0)?;
                let (sub, file): (String, String) = (r.get(2)?, r.get(3)?);
                let path = rical_index::path(folder.clone()).join(sub).join(file);
                Ok((folder, r.get(1)?, path))
            })?
            .collect::<Result<Vec<_>, _>>()
        })
        .unwrap_or_default()
    };
    let total = todo.len();
    let mut done = 0;
    for batch in todo.chunks(48) {
        let looked = rical_index::on_every_core(batch, |(_, _, path)| parts_of(path));
        {
            let mut conn = index.conn();
            let Ok(tx) = conn.transaction() else { return };
            for ((folder, name, _), parts) in batch.iter().zip(looked) {
                // a file that is gone or unreadable is left to try again
                let Some(parts) = parts else { continue };
                for (kind, filename, bytes) in parts {
                    let _ = tx.execute(
                        "INSERT INTO parts (pfolder, pname, kind, filename, pbytes) VALUES (?1, ?2, ?3, ?4, ?5)",
                        rical_index::rusqlite::params![folder, name, kind, filename, bytes as i64],
                    );
                }
                let _ = tx.execute(
                    "INSERT OR REPLACE INTO analysed (afolder, aname) VALUES (?1, ?2)",
                    rical_index::rusqlite::params![folder, name],
                );
            }
            let _ = tx.commit();
        }
        done += batch.len();
        if !progress(done, total) {
            return;
        }
    }
}

/// (kind, file name, bytes) of each attachment of a message file.
fn parts_of(path: &Path) -> Option<Vec<(&'static str, String, usize)>> {
    let bytes = std::fs::read(path).ok()?;
    let msg = mail_parser::MessageParser::new().parse(&bytes)?;
    Some(
        msg.attachments()
            .map(|p| {
                let name = p.attachment_name().unwrap_or_default().to_owned();
                let mime = p.content_type().map_or(String::new(), |c| {
                    format!("{}/{}", c.ctype(), c.subtype().unwrap_or(""))
                });
                (kind_of(&mime, &name), name, p.decoded_len())
            })
            .collect(),
    )
}

/// The folders the index has listed (by their paths): the others are not in
/// any total until [`scan`] reads them.
pub fn scanned(dir: &Path) -> HashSet<PathBuf> {
    let index = cache::open_index(dir);
    let conn = index.conn();
    conn.prepare("SELECT folder FROM folders")
        .and_then(|mut st| {
            st.query_map([], |r| Ok(rical_index::path(r.get::<_, Vec<u8>>(0)?)))?
                .collect::<Result<HashSet<_>, _>>()
        })
        .unwrap_or_default()
}

/// Put every folder's headers into the index kept in `dir`, the ones it has
/// not seen first (each is read once; a later scan reads only what changed).
/// `progress` is told (done, total) after each folder, and may stop the scan
/// by returning false.
pub fn scan(dir: &Path, folders: &[Folder], mut progress: impl FnMut(usize, usize) -> bool) {
    let known = scanned(dir);
    let mut order: Vec<&Folder> = folders.iter().collect();
    order.sort_by_key(|f| known.contains(&f.path));
    for (i, f) in order.iter().enumerate() {
        crate::store::list_cached(f, cache::Cache::open(dir, &f.path));
        if !progress(i + 1, order.len()) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{self, Role};

    const NOW: i64 = 1_800_000_000; // 2027-01-15

    fn mail(from: &str, subject: &str, id: &str, date: i64, pad: usize, att: bool) -> String {
        let d = chrono::DateTime::from_timestamp(date, 0)
            .unwrap()
            .to_rfc2822();
        let (ct, tail) = if att {
            (
                "multipart/mixed; boundary=B",
                "\n--B\nContent-Type: text/plain\n\nhi\n--B\nContent-Type: application/pdf\nContent-Disposition: attachment; filename=a.pdf\n\nxx\n--B--\n",
            )
        } else {
            ("text/plain", "")
        };
        format!(
            "From: {from}\nTo: me@x\nSubject: {subject}\nMessage-ID: <{id}>\nDate: {d}\nMIME-Version: 1.0\nContent-Type: {ct}\n\n{}{tail}",
            "x".repeat(pad)
        )
    }

    /// A mailbox with a few folders and kinds of mail, and its index.
    fn world() -> (tempfile::TempDir, PathBuf, Vec<Folder>) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("mail");
        let mut folders = Vec::new();
        for name in ["INBOX", "Archive"] {
            let p = root.join(name);
            for s in ["cur", "new", "tmp"] {
                std::fs::create_dir_all(p.join(s)).unwrap();
            }
            folders.push(Folder {
                name: name.into(),
                path: p,
                role: Role::Other,
                unread: 0,
                total: 0,
            });
        }
        let put = |f: usize, flags: &str, raw: String| {
            let sub = if flags.is_empty() { "new" } else { "cur" };
            let name = format!(
                "{}{}",
                store::unique_name(),
                if flags.is_empty() {
                    String::new()
                } else {
                    format!(":2,{flags}")
                }
            );
            std::fs::write(folders[f].path.join(sub).join(name), raw).unwrap();
        };
        let year = 365 * DAY;
        // inbox: a big old newsletter read, a small recent unread, a flagged one
        put(
            0,
            "S",
            mail(
                "News <news@list.example>",
                "Weekly 1",
                "n1@x",
                NOW - 2 * year,
                200_000,
                false,
            ),
        );
        put(
            0,
            "S",
            mail(
                "News <news@list.example>",
                "Weekly 2",
                "n2@x",
                NOW - year / 2,
                20_000,
                false,
            ),
        );
        put(
            0,
            "",
            mail(
                "Ann <ann@work.example>",
                "Hello",
                "a1@x",
                NOW - DAY,
                100,
                false,
            ),
        );
        put(
            0,
            "FS",
            mail(
                "Ann <ann@work.example>",
                "Keep",
                "a2@x",
                NOW - 5 * year,
                3_000,
                true,
            ),
        );
        // archive: the same newsletter again, and a replied one
        put(
            1,
            "S",
            mail(
                "News <news@list.example>",
                "Weekly 1",
                "n1@x",
                NOW - 2 * year,
                200_000,
                false,
            ),
        );
        put(
            1,
            "RS",
            mail(
                "Bob <bob@home.example>",
                "Re: lunch",
                "b1@x",
                NOW - 40 * DAY,
                500,
                false,
            ),
        );
        (dir, root, folders)
    }

    fn indexed() -> (tempfile::TempDir, PathBuf) {
        let (dir, _root, folders) = world();
        let cache = dir.path().join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        let mut seen = 0;
        scan(&cache, &folders, |done, total| {
            seen = done;
            assert_eq!(total, 2);
            true
        });
        assert_eq!(seen, 2);
        (dir, cache)
    }

    #[test]
    fn totals_and_every_slice_add_up() {
        let (_d, cache) = indexed();
        let all = Filter::default();
        let b = breakdown(&cache, &all, Slice::Folder, NOW, 10);
        assert_eq!(b.messages, 6);
        // (what is attached and the ideas overlap, or cover only part)
        for s in Slice::ALL
            .into_iter()
            .filter(|s| !matches!(s, Slice::Type | Slice::Ideas))
        {
            let b = breakdown(&cache, &all, s, NOW, 100);
            assert_eq!(b.rows.iter().map(|r| r.messages).sum::<u64>(), 6, "{s:?}");
            assert_eq!(
                b.rows.iter().map(|r| r.bytes).sum::<u64>(),
                b.bytes,
                "{s:?}"
            );
        }
        // by sender, the newsletter is the heaviest and first
        let b = breakdown(&cache, &all, Slice::Sender, NOW, 10);
        assert_eq!(b.rows[0].key, "news@list.example");
        assert_eq!(b.rows[0].messages, 3);
        let b = breakdown(&cache, &all, Slice::Domain, NOW, 10);
        assert_eq!(b.rows[0].label, "list.example");
        // the limit says how many were left out
        let b = breakdown(&cache, &all, Slice::Sender, NOW, 1);
        assert_eq!((b.rows.len(), b.more), (1, 2));
    }

    #[test]
    fn drilling_into_a_row_picks_what_the_row_counted() {
        let (_d, cache) = indexed();
        let all = Filter::default();
        for s in Slice::ALL {
            let b = breakdown(&cache, &all, s, NOW, 100);
            for row in &b.rows {
                let f = narrow(&all, s, &row.key, NOW);
                let got = breakdown(&cache, &f, Slice::Folder, NOW, 100);
                assert_eq!(
                    (got.messages, got.bytes),
                    (row.messages, row.bytes),
                    "{s:?} {}",
                    row.label
                );
            }
        }
    }

    #[test]
    fn filters_combine_and_states_follow_the_file_names() {
        let (_d, cache) = indexed();
        let n = |f: &Filter| breakdown(&cache, f, Slice::Folder, NOW, 9).messages;
        assert_eq!(
            n(&Filter {
                flagged: Some(true),
                ..Default::default()
            }),
            1
        );
        assert_eq!(
            n(&Filter {
                unread: Some(true),
                ..Default::default()
            }),
            1
        );
        assert_eq!(
            n(&Filter {
                answered: Some(true),
                ..Default::default()
            }),
            1
        );
        assert_eq!(
            n(&Filter {
                attachments: Some(true),
                ..Default::default()
            }),
            1
        );
        assert_eq!(
            n(&Filter {
                larger: Some(100_000),
                ..Default::default()
            }),
            2
        );
        assert_eq!(
            n(&Filter {
                larger: Some(100_000),
                before: Some(NOW - 365 * DAY),
                flagged: Some(false),
                ..Default::default()
            }),
            2
        );
        // two copies of one newsletter, nothing else repeats
        assert_eq!(
            n(&Filter {
                duplicates: true,
                ..Default::default()
            }),
            2
        );
    }

    #[test]
    fn folders_can_be_picked_or_left_out_and_messages_come_in_order() {
        let (dir, cache) = indexed();
        let inbox = dir.path().join("mail/INBOX");
        let only = Filter {
            folders: Some(vec![inbox.clone()]),
            ..Default::default()
        };
        let b = breakdown(&cache, &only, Slice::Folder, NOW, 9);
        assert_eq!(b.messages, 4);
        let not = Filter {
            exclude: vec![inbox.clone()],
            ..Default::default()
        };
        assert_eq!(breakdown(&cache, &not, Slice::Folder, NOW, 9).messages, 2);
        let nowhere = Filter {
            folders: Some(vec![]),
            ..Default::default()
        };
        assert_eq!(
            breakdown(&cache, &nowhere, Slice::Folder, NOW, 9).messages,
            0
        );

        let big = messages(&cache, &Filter::default(), Order::Biggest, 3);
        assert_eq!(big.len(), 3);
        assert!(big[0].size >= big[1].size && big[1].size >= big[2].size);
        assert!(big[0].path.is_file());
        let old = messages(&cache, &Filter::default(), Order::Oldest, 1);
        assert_eq!(old[0].subject, "Keep");
        assert!(old[0].flagged && !old[0].unread);
    }

    /// Mailboxes as `account/folder`, each with the messages (flags, raw) it holds.
    fn accounts(
        spec: &[(&str, &[(&str, String)])],
    ) -> (tempfile::TempDir, PathBuf, PathBuf, Vec<Folder>) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("mail");
        let cache = dir.path().join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        let mut folders = Vec::new();
        for (name, msgs) in spec {
            let p = root.join(name);
            for s in ["cur", "new", "tmp"] {
                std::fs::create_dir_all(p.join(s)).unwrap();
            }
            for (flags, raw) in *msgs {
                let file = format!("{}:2,{flags}", store::unique_name());
                std::fs::write(p.join("cur").join(file), raw).unwrap();
            }
            folders.push(Folder {
                name: (*name).into(),
                path: p,
                role: Role::Other,
                unread: 0,
                total: 0,
            });
        }
        scan(&cache, &folders, |_, _| true);
        (dir, root, cache, folders)
    }

    /// The account of a folder under `root`: the first folder in its path.
    fn acct(root: &Path) -> impl Fn(&Path) -> String + '_ {
        move |f| {
            f.strip_prefix(root)
                .ok()
                .and_then(|p| p.components().next())
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .unwrap_or_default()
        }
    }

    #[test]
    fn of_copies_the_one_to_keep_is_all_mail_then_inbox_and_only_within_an_account() {
        let m = |id: &str, pad: usize| mail("A <a@x.example>", "Hi", id, NOW - DAY, pad, false);
        let (_d, root, cache, _f) = accounts(&[
            ("g/INBOX", &[("S", m("one@x", 100)), ("S", m("two@x", 100))]),
            ("g/Archive", &[("S", m("one@x", 100))]),
            (
                "g/[Gmail]/All Mail",
                &[("S", m("one@x", 100)), ("S", m("two@x", 100))],
            ),
            ("g/Starred", &[("FS", m("three@x", 100))]),
            (
                "g/Other",
                &[("S", m("three@x", 100)), ("S", m("four@x", 100))],
            ),
            // another account has the same mail: not a duplicate of g's
            (
                "h/INBOX",
                &[("S", m("one@x", 100)), ("S", m("four@x", 100))],
            ),
            // same id, different size: not the same message
            ("h/Archive", &[("S", m("four@x", 5000))]),
        ]);
        let got = extras(&cache, &acct(&root), &Filter::default());
        let places: Vec<String> = got
            .iter()
            .map(|m| {
                m.copy
                    .folder
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        let mut places = places;
        places.sort();
        // one@x: kept in All Mail, so INBOX and Archive go; two@x: INBOX goes;
        // three@x: the flagged copy is kept, so Other goes
        assert_eq!(
            places,
            ["g/Archive", "g/INBOX", "g/INBOX", "g/Other"],
            "{places:?}"
        );
        assert!(
            got.iter()
                .all(|m| m.copy.path.is_file() && m.keeper.is_file())
        );

        // a folder left out takes no part: its copy is neither kept nor removed
        let f = Filter {
            exclude: vec![root.join("g/[Gmail]/All Mail")],
            ..Filter::default()
        };
        let got = extras(&cache, &acct(&root), &f);
        let mut places: Vec<String> = got
            .iter()
            .map(|m| {
                m.copy
                    .folder
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        places.sort();
        // one@x is now in INBOX and Archive: Archive goes; two@x only in INBOX
        assert_eq!(places, ["g/Archive", "g/Other"], "{places:?}");

        // and what the rest of the filter picks is all that is returned
        let f = Filter {
            folders: Some(vec![root.join("g/Archive")]),
            ..Filter::default()
        };
        assert_eq!(extras(&cache, &acct(&root), &f).len(), 1);
    }

    fn raw(extra: &str, id: &str, date: i64, parts: &[(&str, &str, usize)]) -> String {
        let d = chrono::DateTime::from_timestamp(date, 0)
            .unwrap()
            .to_rfc2822();
        let mut s = format!(
            "From: A <a@x.example>\nTo: me@x\nSubject: s\nMessage-ID: <{id}>\nDate: {d}\n{extra}MIME-Version: 1.0\nContent-Type: multipart/mixed; boundary=B\n\n--B\nContent-Type: text/plain\n\nhi\n"
        );
        for (mime, name, n) in parts {
            let body = "QUJD".repeat(*n / 4);
            s += &format!(
                "--B\nContent-Type: {mime}; name=\"{name}\"\nContent-Disposition: attachment; filename=\"{name}\"\nContent-Transfer-Encoding: base64\n\n{body}\n"
            );
        }
        s + "--B--\n"
    }

    #[test]
    fn lists_and_bulk_mail_are_told_from_the_headers() {
        let (_d, _root, cache, _f) = accounts(&[(
            "a/INBOX",
            &[
                (
                    "S",
                    raw(
                        "List-Id: Rust Users <users.rust.example>\n",
                        "l1@x",
                        NOW - DAY,
                        &[],
                    ),
                ),
                (
                    "S",
                    raw("List-Unsubscribe: <mailto:u@x>\n", "l2@x", NOW - DAY, &[]),
                ),
                ("S", raw("Precedence: bulk\n", "l3@x", NOW - DAY, &[])),
                ("S", raw("Auto-Submitted: no\n", "l4@x", NOW - DAY, &[])),
                ("S", raw("", "l5@x", NOW - DAY, &[])),
            ],
        )]);
        let b = breakdown(&cache, &Filter::default(), Slice::List, NOW, 9);
        let keys: Vec<(&str, u64)> = b
            .rows
            .iter()
            .map(|r| (r.key.as_str(), r.messages))
            .collect();
        assert!(keys.contains(&("users.rust.example", 1)), "{keys:?}");
        assert!(keys.contains(&("", 4)), "{keys:?}");
        let bulk = |on| {
            let f = Filter {
                bulk: Some(on),
                ..Filter::default()
            };
            breakdown(&cache, &f, Slice::Folder, NOW, 9).messages
        };
        assert_eq!((bulk(true), bulk(false)), (3, 2));
        let f = narrow(&Filter::default(), Slice::List, "users.rust.example", NOW);
        assert_eq!(breakdown(&cache, &f, Slice::Folder, NOW, 9).messages, 1);
    }

    #[test]
    fn big_messages_are_looked_inside_for_what_is_attached() {
        let big = raw(
            "",
            "b1@x",
            NOW - 3 * 365 * DAY,
            &[
                ("application/pdf", "scan.pdf", 300_000),
                ("image/jpeg", "me.jpg", 120_000),
            ],
        );
        let zip = raw(
            "",
            "b2@x",
            NOW - DAY,
            &[("application/zip", "all.zip", 400_000)],
        );
        let small = raw(
            "",
            "s1@x",
            NOW - DAY,
            &[("application/pdf", "tiny.pdf", 100)],
        );
        let (_d, _root, cache, _f) =
            accounts(&[("a/INBOX", &[("S", big), ("S", zip), ("S", small)])]);
        assert_eq!(pending_analysis(&cache), 2);
        let mut steps = Vec::new();
        analyse(&cache, |done, total| {
            steps.push((done, total));
            true
        });
        assert_eq!(steps.last(), Some(&(2, 2)));
        assert_eq!(pending_analysis(&cache), 0);
        // nothing left to do the second time
        analyse(&cache, |_, _| panic!("nothing to look at"));

        let all = Filter::default();
        let b = breakdown(&cache, &all, Slice::Type, NOW, 9);
        let kinds: Vec<(&str, u64)> = b
            .rows
            .iter()
            .map(|r| (r.key.as_str(), r.messages))
            .collect();
        // biggest first: the zip, then the pdf, then the jpeg; the small message was not looked at
        assert_eq!(
            kinds,
            [("archive", 1), ("pdf", 1), ("image", 1)],
            "{kinds:?}"
        );
        assert!(
            b.rows[0].bytes >= 290_000 && b.rows[0].bytes <= 310_000,
            "{}",
            b.rows[0].bytes
        );
        assert_eq!(b.rows[0].label, "Archives");

        // drilling into a kind picks the messages that have one
        let f = narrow(&all, Slice::Type, "pdf", NOW);
        let got = messages(&cache, &f, Order::Biggest, 9);
        assert_eq!(got.len(), 1);
        assert!(got[0].size > 300_000);
    }

    #[test]
    fn kinds_come_from_the_type_or_the_name() {
        assert_eq!(kind_of("image/png", "x"), "image");
        assert_eq!(kind_of("application/octet-stream", "Report.PDF"), "pdf");
        assert_eq!(kind_of("application/octet-stream", "a.docx"), "document");
        assert_eq!(kind_of("application/vnd.ms-excel", ""), "spreadsheet");
        assert_eq!(kind_of("application/x-zip-compressed", ""), "archive");
        assert_eq!(kind_of("application/octet-stream", "mystery"), "other");
    }

    #[test]
    fn ideas_count_what_each_picks_and_narrowing_applies_it() {
        let old = NOW - 3 * 365 * DAY;
        let (_d, _root, cache, _f) = accounts(&[(
            "a/INBOX",
            &[
                ("S", raw("List-Id: <news.example>\n", "i1@x", old, &[])),
                ("RS", raw("List-Id: <news.example>\n", "i2@x", old, &[])),
                (
                    "S",
                    raw(
                        "",
                        "i3@x",
                        NOW - DAY,
                        &[("application/pdf", "big.pdf", 6_000_000)],
                    ),
                ),
            ],
        )]);
        let b = breakdown(&cache, &Filter::default(), Slice::Ideas, NOW, 9);
        let by: std::collections::HashMap<&str, u64> = b
            .rows
            .iter()
            .map(|r| (r.key.as_str(), r.messages))
            .collect();
        // only the unanswered old list message; the answered one is left out
        assert_eq!(by.get("bulk-unanswered"), Some(&1), "{by:?}");
        assert_eq!(by.get("big-attachments"), Some(&1), "{by:?}");
        assert_eq!(by.get("lists"), Some(&2), "{by:?}");
        assert!(
            !by.contains_key("bulk-unread"),
            "an empty idea is left out: {by:?}"
        );
        // the biggest comes first
        assert_eq!(b.rows[0].key, "big-attachments");
        let f = narrow(&Filter::default(), Slice::Ideas, "bulk-unanswered", NOW);
        assert_eq!(breakdown(&cache, &f, Slice::Folder, NOW, 9).messages, 1);
    }
    #[test]
    fn a_rescan_sees_what_went_and_what_came() {
        let (dir, cache) = indexed();
        let found = messages(&cache, &Filter::default(), Order::Biggest, 1);
        std::fs::remove_file(&found[0].path).unwrap();
        let folders: Vec<Folder> = ["INBOX", "Archive"]
            .iter()
            .map(|n| Folder {
                name: (*n).into(),
                path: dir.path().join("mail").join(n),
                role: Role::Other,
                unread: 0,
                total: 0,
            })
            .collect();
        scan(&cache, &folders, |_, _| true);
        assert_eq!(
            breakdown(&cache, &Filter::default(), Slice::Folder, NOW, 9).messages,
            5
        );
        assert_eq!(scanned(&cache).len(), 2);
    }
}

#[cfg(test)]
mod timing {
    use super::*;

    /// On a copy of a real index (its folder holds `headers.sqlite`):
    /// `RICAL_TIMING_CACHE=DIR cargo test -p rical-maildir --release storage::timing -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_mailbox_timing() {
        let Some(dir) = std::env::var_os("RICAL_TIMING_CACHE") else {
            return;
        };
        let dir = PathBuf::from(dir);
        let now = chrono::Utc::now().timestamp();
        let all = Filter::default();
        for pass in ["cold", "warm"] {
            for s in Slice::ALL {
                let t = std::time::Instant::now();
                let b = breakdown(&dir, &all, s, now, 50);
                println!(
                    "{pass} {:>11}: {:>6} rows of {} messages, {:.1} GB, in {:?}",
                    s.name(),
                    b.rows.len() + b.more,
                    b.messages,
                    b.bytes as f64 / 1e9,
                    t.elapsed()
                );
            }
        }
        let dup = Filter {
            duplicates: true,
            ..Filter::default()
        };
        let t = std::time::Instant::now();
        let b = breakdown(&dir, &dup, Slice::Folder, now, 5);
        println!(
            "duplicates: {} messages, {:.2} GB, in {:?}",
            b.messages,
            b.bytes as f64 / 1e9,
            t.elapsed()
        );
        for r in &b.rows {
            println!(
                "  dup in {}: {} messages, {} MB",
                r.label,
                r.messages,
                r.bytes >> 20
            );
        }
        let big = Filter {
            larger: Some(5 << 20),
            ..Filter::default()
        };
        let t = std::time::Instant::now();
        let m = messages(&dir, &big, Order::Biggest, 200);
        println!("200 biggest: {} in {:?}", m.len(), t.elapsed());
        let t = std::time::Instant::now();
        let s = scanned(&dir);
        println!("scanned folders: {} in {:?}", s.len(), t.elapsed());
        for kb in [128u64, 256, 512, 1024, 5120] {
            let f = Filter {
                attachments: Some(true),
                larger: Some(kb * 1024),
                ..Filter::default()
            };
            let b = breakdown(&dir, &f, Slice::Folder, now, 1);
            println!(
                "with attachments, at least {kb} KB: {} messages, {:.2} GB",
                b.messages,
                b.bytes as f64 / 1e9
            );
        }
        let none = Filter {
            attachments: Some(false),
            larger: Some(1 << 20),
            ..Filter::default()
        };
        let b = breakdown(&dir, &none, Slice::Folder, now, 1);
        println!(
            "no attachments flag, over 1 MB: {} messages, {:.2} GB",
            b.messages,
            b.bytes as f64 / 1e9
        );
        if let Some(root) = std::env::var_os("RICAL_TIMING_ROOT") {
            let root = PathBuf::from(root);
            let t = std::time::Instant::now();
            let got = extras(
                &dir,
                &|f| {
                    f.strip_prefix(&root)
                        .ok()
                        .and_then(|p| p.components().next())
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .unwrap_or_default()
                },
                &Filter::default(),
            );
            let bytes: u64 = got.iter().map(|m| m.copy.size).sum();
            println!(
                "extras: {} copies, {:.2} GB, in {:?}",
                got.len(),
                bytes as f64 / 1e9,
                t.elapsed()
            );
            let mut by: std::collections::BTreeMap<String, (u64, u64)> = Default::default();
            for m in &got {
                let e = by
                    .entry(
                        m.copy
                            .folder
                            .strip_prefix(&root)
                            .unwrap_or(&m.copy.folder)
                            .to_string_lossy()
                            .into_owned(),
                    )
                    .or_default();
                e.0 += 1;
                e.1 += m.copy.size;
            }
            let mut v: Vec<_> = by.into_iter().collect();
            v.sort_by_key(|(_, (_, b))| std::cmp::Reverse(*b));
            for (f, (n, b)) in v.iter().take(8) {
                println!("  extra in {f}: {n} copies, {} MB", b >> 20);
            }
        }
    }
}

#[cfg(test)]
mod rebuild_timing {
    use super::*;

    /// Fill a new index from a real mailbox, look inside its big messages,
    /// and total it up (reads the mail, changes none):
    /// `RICAL_TIMING_ROOT=~/mail RICAL_TIMING_NEW=/tmp/idx cargo test -p rical-maildir --release rebuild_timing -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_rebuild_timing() {
        let (Some(root), Some(dir)) = (
            std::env::var_os("RICAL_TIMING_ROOT"),
            std::env::var_os("RICAL_TIMING_NEW"),
        ) else {
            return;
        };
        let (root, dir) = (PathBuf::from(root), PathBuf::from(dir));
        std::fs::create_dir_all(&dir).unwrap();
        let folders = crate::store::folders(&root).unwrap();
        let t = std::time::Instant::now();
        scan(&dir, &folders, |_, _| true);
        println!("scan: {} folders in {:?}", folders.len(), t.elapsed());
        let t = std::time::Instant::now();
        println!("to look inside: {}", pending_analysis(&dir));
        let mut last = 0;
        analyse(&dir, |done, total| {
            if done - last >= 300 || done == total {
                println!("  analysed {done} of {total} after {:?}", t.elapsed());
                last = done;
            }
            true
        });
        println!("analyse: {:?}", t.elapsed());
        let now = chrono::Utc::now().timestamp();
        for s in [Slice::List, Slice::Type, Slice::Ideas] {
            let t = std::time::Instant::now();
            let b = breakdown(&dir, &Filter::default(), s, now, 8);
            println!(
                "{} ({} messages, {:.1} GB) in {:?}",
                s.name(),
                b.messages,
                b.bytes as f64 / 1e9,
                t.elapsed()
            );
            for r in &b.rows {
                println!(
                    "   {:>10} {:>6}  {}",
                    format!("{:.0} MB", r.bytes as f64 / 1e6),
                    r.messages,
                    r.label
                );
            }
        }
    }
}
