//! Mail's commands: what `:` completes and keys run.

use rical_ui::command::{Arg, Context, Kind, Spec};

pub const LIST: Context = Context(1);
pub const WRITE: Context = Context(2);
pub const STORAGE: Context = Context(4);
pub const REVIEW: Context = Context(8);
pub const ALL: Context = LIST.or(WRITE).or(STORAGE).or(REVIEW);

const fn spec(name: &'static str, help: &'static str) -> Spec {
    Spec {
        name,
        aliases: &[],
        help,
        contexts: LIST,
        args: &[],
        flags: &[],
    }
}

const fn arg(name: &'static str, kind: Kind) -> Arg {
    Arg {
        name,
        kind,
        optional: false,
        rest: false,
    }
}

const fn text(name: &'static str, kind: &'static str) -> Arg {
    Arg {
        name,
        kind: Kind::Text(kind),
        optional: true,
        rest: true,
    }
}

pub static SPECS: &[Spec] = &[
    // moving around
    Spec {
        args: &[arg(
            "which",
            Kind::Choice(&[
                "next",
                "prev",
                "first",
                "last",
                "next-unread",
                "prev-unread",
            ]),
        )],
        ..spec(
            "select",
            "Select the next, previous, first or last message, or the next unread",
        )
    },
    spec("open", "Read the selected message"),
    spec("open-tab", "Read the selected message in a tab of its own"),
    spec("back", "Clear the search, or go back to the list"),
    Spec {
        aliases: &["cd", "go"],
        args: &[arg("folder", Kind::Dynamic("folder"))],
        ..spec(
            "folder",
            "Show a folder, or the next or previous one in the list",
        )
    },
    spec("outbox", "Show what is waiting to be sent"),
    Spec {
        aliases: &["za"],
        args: &[Arg {
            name: "how",
            kind: Kind::Choice(&["toggle", "close", "open", "close-all", "open-all"]),
            optional: true,
            rest: false,
        }],
        ..spec(
            "fold",
            "Fold a conversation to its first message, or open it (toggle by default); acting on a folded one acts on all of it",
        )
    },
    Spec {
        args: &[
            arg(
                "by",
                Kind::Choice(&["date", "from", "subject", "size", "reverse"]),
            ),
            Arg {
                name: "then",
                kind: Kind::Choice(&["reverse"]),
                optional: true,
                rest: false,
            },
        ],
        ..spec(
            "sort",
            "Order the list: by date (newest first), from, subject or size; add reverse for the other way",
        )
    },
    Spec {
        contexts: ALL,
        aliases: &["t"],
        args: &[Arg {
            name: "which",
            kind: Kind::Text("tab"),
            optional: true,
            rest: false,
        }],
        ..spec(
            "tab",
            "Go to a tab: the mail, or a message being written (next, prev, mail, or a number)",
        )
    },
    Spec {
        contexts: ALL,
        ..spec(
            "tab-close",
            "Close this message being written (asks if it is unsaved)",
        )
    },
    Spec {
        aliases: &["all"],
        args: &[arg(
            "kind",
            Kind::Choice(&["inbox", "drafts", "sent", "archive", "junk", "trash"]),
        )],
        ..spec(
            "unified",
            "Show a kind of folder from every account together: all inboxes, all drafts…",
        )
    },
    spec("folders", "Show or hide the list of folders"),
    Spec {
        args: &[arg("which", Kind::Dynamic("fold"))],
        ..spec(
            "fold-folder",
            "Fold or open part of the folder list: an account, a folder with folders in it, or * for all accounts together",
        )
    },
    Spec {
        aliases: &["find"],
        args: &[text("text", "text")],
        ..spec(
            "filter",
            "Filter this folder as you type: words, from:, to:, subject:, body:, date:, unread, flagged",
        )
    },
    Spec {
        aliases: &["s"],
        args: &[text("query", "query")],
        ..spec(
            "search",
            "Search all your mail with your search tool (mu…), or every folder; without words, the filters helper",
        )
    },
    Spec {
        aliases: &["filters"],
        ..spec(
            "search-helper",
            "Build a search from a form: from, to, subject, dates, folders, flags",
        )
    },
    spec(
        "search-box",
        "Search all mail for what is in the filter box (or open the search helper)",
    ),
    spec(
        "index",
        "Update the search index (runs your `index` command, or the tool's own)",
    ),
    Spec {
        args: &[Arg {
            name: "on",
            kind: Kind::Choice(&["on", "off", "toggle"]),
            optional: true,
            rest: false,
        }],
        ..spec("threads", "Show messages in conversations, or one by one")
    },
    // writing
    Spec {
        aliases: &["new", "write"],
        args: &[text("to", "to")],
        ..spec("compose", "Write a new message")
    },
    spec("reply", "Reply to the sender"),
    Spec {
        aliases: &["reply-all"],
        ..spec("replyall", "Reply to everyone")
    },
    spec("forward", "Forward the message"),
    spec("edit", "Carry on writing the selected draft"),
    // dealing with it
    spec("archive", "Move the message to the archive"),
    Spec {
        aliases: &["rm"],
        contexts: LIST.or(REVIEW),
        ..spec(
            "delete",
            "Move the message to the trash (delete it for good from the trash)",
        )
    },
    spec("junk", "Move the message to junk"),
    Spec {
        aliases: &["mv"],
        args: &[arg("folder", Kind::Dynamic("folder"))],
        ..spec("move", "Move the message to a folder")
    },
    Spec {
        args: &[Arg {
            name: "as",
            kind: Kind::Choice(&["read", "unread", "toggle"]),
            optional: true,
            rest: false,
        }],
        ..spec("mark", "Mark the message read or unread")
    },
    spec("flag", "Flag or unflag the message (or the picked ones)"),
    Spec {
        contexts: LIST.or(REVIEW),
        args: &[arg(
            "which",
            Kind::Choice(&["toggle", "thread", "all", "none"]),
        )],
        ..spec(
            "pick",
            "Pick messages to act on together: toggle this one and move on, its whole conversation, all, or none",
        )
    },
    Spec {
        contexts: LIST.or(STORAGE).or(REVIEW),
        ..spec("undo", "Undo the last move or mark, or clean-up")
    },
    // what is in it
    spec("links", "List the links in the message, and open one"),
    Spec {
        args: &[
            arg("what", Kind::Choice(&["open", "save", "all"])),
            Arg {
                name: "which",
                kind: Kind::Text("attachment"),
                optional: true,
                rest: true,
            },
        ],
        ..spec(
            "attachment",
            "Open or save an attachment (by number or name)",
        )
    },
    Spec {
        args: &[arg("number", Kind::Text("link"))],
        ..spec(
            "open-link",
            "Open link N of the message, after showing where it goes",
        )
    },
    spec("invite", "Open the invitation in the calendar"),
    spec(
        "unsubscribe",
        "Leave the mailing list this message came from (asks first)",
    ),
    Spec {
        args: &[arg("answer", Kind::Choice(&["accept", "maybe", "decline"]))],
        ..spec(
            "rsvp",
            "Answer an invitation by mail to its organiser (when the calendar does not do it)",
        )
    },
    Spec {
        aliases: &["person"],
        args: &[Arg {
            name: "address",
            kind: Kind::Text("address"),
            optional: true,
            rest: false,
        }],
        ..spec(
            "contact",
            "Open the sender, or the given address, in the contacts (add them if new)",
        )
    },
    Spec {
        contexts: LIST.or(REVIEW),
        args: &[Arg {
            name: "as",
            kind: Kind::Choice(&["html", "text", "toggle"]),
            optional: true,
            rest: false,
        }],
        ..spec(
            "view",
            "Show a message as its HTML (nothing is fetched) or as text; toggles by default",
        )
    },
    Spec {
        contexts: LIST.or(REVIEW),
        ..spec(
            "images",
            "Load this message's images from the web (tells the sender you opened it)",
        )
    },
    spec("headers", "Show every header of the message"),
    spec("source", "Show the message as it is on disk"),
    // the outside
    spec("reload", "Read the folders again"),
    Spec {
        args: &[text("name", "folder")],
        ..spec("mkdir", "Make a new folder (for example work/Projects)")
    },
    spec("export", "Save the message to a file (.eml)"),
    spec("wake", "Send what is queued now (runs your `send` command)"),
    spec(
        "unsend",
        "Take back the message just sent, if it is still held back, and reopen it",
    ),
    spec("retry", "Try the messages that failed to send again"),
    // what takes up the space
    Spec {
        contexts: LIST.or(STORAGE).or(REVIEW),
        ..spec(
            "storage",
            "Show what takes up the space in the mailbox, cut by folder, sender, age, size…",
        )
    },
    Spec {
        contexts: STORAGE,
        args: &[Arg {
            name: "by",
            kind: Kind::Choice(&[
                "next",
                "prev",
                "folder",
                "sender",
                "domain",
                "year",
                "age",
                "size",
                "attachments",
                "state",
                "list",
                "type",
                "ideas",
            ]),
            optional: true,
            rest: false,
        }],
        ..spec(
            "slice",
            "Cut the messages another way (keys 1–9 and 0 pick one)",
        )
    },
    Spec {
        contexts: STORAGE.or(REVIEW),
        args: &[arg(
            "which",
            Kind::Choice(&["next", "prev", "first", "last", "page-down", "page-up"]),
        )],
        ..spec(
            "row",
            "Move to another row of the breakdown, or message of the list",
        )
    },
    Spec {
        contexts: STORAGE,
        ..spec(
            "narrow",
            "Look only at the messages of the selected row (on a message: open it in a tab)",
        )
    },
    Spec {
        contexts: STORAGE,
        args: &[Arg {
            name: "how",
            kind: Kind::Choice(&["all"]),
            optional: true,
            rest: false,
        }],
        ..spec(
            "widen",
            "Undo the last narrowing (all: back to the whole mailbox)",
        )
    },
    Spec {
        contexts: STORAGE,
        ..spec(
            "scan",
            "Count the folders that have not been counted yet, and what changed",
        )
    },
    Spec {
        contexts: STORAGE,
        ..spec(
            "duplicates",
            "Narrow to messages that are in more than one place, or back (the copy to keep is chosen for you)",
        )
    },
    Spec {
        contexts: STORAGE,
        args: &[Arg {
            name: "where",
            kind: Kind::Choice(&["tab", "list"]),
            optional: true,
            rest: false,
        }],
        ..spec(
            "review",
            "Look at the messages picked in a tab of their own, to read and act on them one by one (list: in the mail list instead)",
        )
    },
    Spec {
        contexts: STORAGE,
        args: &[Arg {
            name: "which",
            kind: Kind::Choice(&["toggle", "rows", "messages"]),
            optional: true,
            rest: false,
        }],
        ..spec(
            "pane",
            "Move between the breakdown and the biggest messages beside it",
        )
    },
    Spec {
        contexts: STORAGE,
        args: &[Arg {
            name: "how",
            kind: Kind::Choice(&["on", "off", "toggle"]),
            optional: true,
            rest: false,
        }],
        ..spec(
            "hide-trash",
            "Leave the Trash folders out of the totals and lists, or put them back",
        )
    },
    Spec {
        contexts: STORAGE,
        ..spec(
            "cleanup",
            "Move the messages picked to the Trash (asks first; undo brings them back)",
        )
    },
    Spec {
        aliases: &["preferences", "prefs"],
        contexts: ALL,
        ..spec("settings", "Change the settings (saved to the config file)")
    },
    Spec {
        contexts: ALL,
        ..spec("about", "The version, licence and details for a bug report")
    },
    Spec {
        aliases: &["shortcuts"],
        contexts: ALL,
        ..spec("help", "Show key bindings")
    },
    Spec {
        aliases: &["q"],
        contexts: ALL,
        ..spec("quit", "Quit")
    },
    // writing, in the editor window
    Spec {
        contexts: WRITE,
        ..spec("send", "Queue the message to be sent")
    },
    Spec {
        contexts: WRITE,
        aliases: &["draft"],
        ..spec("save", "Keep the message as a draft")
    },
    Spec {
        contexts: WRITE,
        aliases: &["close"],
        ..spec(
            "discard",
            "Close without sending (asks if there is something to lose)",
        )
    },
    Spec {
        contexts: WRITE,
        args: &[text("file", "file")],
        ..spec("attach", "Attach a file (without one, choose)")
    },
    Spec {
        contexts: WRITE,
        args: &[text("file", "attached")],
        ..spec("detach", "Remove an attachment (the last without a name)")
    },
    Spec {
        contexts: WRITE,
        args: &[arg(
            "field",
            Kind::Choice(&["cc", "bcc", "to", "subject", "body"]),
        )],
        ..spec("field", "Go to a field, showing Cc or Bcc if needed")
    },
    Spec {
        contexts: WRITE,
        args: &[arg("identity", Kind::Dynamic("identity"))],
        ..spec("from", "Send from another of your addresses")
    },
    Spec {
        contexts: WRITE,
        aliases: &["external"],
        ..spec("edit-external", "Edit the message in your own editor")
    },
    Spec {
        contexts: WRITE,
        args: &[Arg {
            name: "what",
            kind: Kind::Choice(&["paragraph", "all"]),
            optional: true,
            rest: false,
        }],
        ..spec(
            "reflow",
            "Wrap the paragraph at the cursor (or everything) at the wrap column",
        )
    },
    Spec {
        contexts: WRITE,
        ..spec("quote", "Quote the selected lines (or this one) with >")
    },
    Spec {
        contexts: WRITE,
        ..spec(
            "unquote",
            "Remove one level of > from the selected lines (or this one)",
        )
    },
    Spec {
        contexts: WRITE,
        ..spec("signature", "Add your signature below")
    },
    Spec {
        contexts: WRITE,
        args: &[Arg {
            name: "on",
            kind: Kind::Choice(&["on", "off", "toggle"]),
            optional: true,
            rest: false,
        }],
        ..spec(
            "markdown",
            "Write this message in Markdown: sent as written, with an HTML alternative",
        )
    },
    Spec {
        contexts: WRITE,
        args: &[arg(
            "what",
            Kind::Choice(&["bold", "italic", "code", "link", "heading", "list"]),
        )],
        ..spec(
            "format",
            "Format the selection (or what you type next) in Markdown",
        )
    },
    Spec {
        contexts: WRITE,
        ..spec("count", "Words, lines and the longest line")
    },
];

/// What the help dialog lists.
pub const HELP: rical_ui::help::Commands = rical_ui::help::Commands {
    specs: SPECS,
    all: ALL,
    views: &[
        ("list", "Mail"),
        ("write", "Writing"),
        ("storage", "Storage"),
        ("review", "Review"),
    ],
};

#[cfg(test)]
mod tests {
    use super::*;
    use rical_ui::binds::Binds;

    #[test]
    fn defaults_parse_and_run_real_commands() {
        let binds = Binds::parse(include_str!("binds.conf")).unwrap();
        let registry = rical_ui::command::Registry { specs: SPECS };
        for section in binds.sections.values() {
            for action in section.values().flatten() {
                for line in action.run.iter().chain(action.prefill.iter()) {
                    let name = line.split_whitespace().next().unwrap_or("");
                    if name.is_empty() {
                        continue;
                    }
                    assert!(
                        registry.resolve(name, ALL).is_ok(),
                        "binds.conf runs unknown command {name:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn every_bound_line_parses_with_its_arguments() {
        let binds = Binds::parse(include_str!("binds.conf")).unwrap();
        let registry = rical_ui::command::Registry { specs: SPECS };
        for (section, keys) in &binds.sections {
            let context = match section.as_str() {
                "list" => LIST,
                "write" => WRITE,
                "storage" => STORAGE,
                "review" => REVIEW,
                _ => ALL,
            };
            for action in keys.values().flatten() {
                for line in &action.run {
                    assert!(
                        registry.parse(line, context).is_ok(),
                        "[{section}] binds.conf runs “{line}”, which does not parse"
                    );
                }
            }
        }
    }

    #[test]
    fn names_are_unique() {
        let mut names: Vec<&str> = SPECS.iter().flat_map(|s| s.names()).collect();
        let n = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), n);
    }
}
