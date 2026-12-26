//! The command registry: every group and command wsx exposes, with
//! the usage strings and blurbs `help` renders from.
//!
//! This table is the single source of truth for what the CLI advertises.
//! A command that dispatches in `run` but is missing here is invisible to
//! `wsx help`; `tests::registry_matches_dispatched_groups` guards that.

pub struct CmdInfo {
    pub usage: &'static str,
    pub blurb: &'static str,
}

pub struct GroupInfo {
    pub name: &'static str,
    pub blurb: &'static str,
    /// Usage line for a group that is itself a command, with no subcommands.
    pub usage: Option<&'static str>,
    pub commands: &'static [CmdInfo],
}

pub static GROUPS: &[GroupInfo] = &[
    GroupInfo {
        name: "new",
        blurb: "Create a workspace, start its agent, and give it a task",
        usage: Some("wsx new [--no-yolo] [--agent <kind>] [<repo> [task...]]"),
        commands: &[],
    },
    GroupInfo {
        name: "mobile",
        blurb: "Phone-sized view for driving wsx over ssh: repos, workspaces, agent chat",
        usage: Some("wsx mobile"),
        commands: &[],
    },
    GroupInfo {
        name: "workspace",
        blurb: "Create, list, rename, and archive workspaces",
        usage: None,
        commands: &[
            CmdInfo {
                usage: "create <repo> [--name <slug>] [--yolo] [--shared] [--start [--json]] [--agent <kind>] [--prompt <text>] [--continues <slug>] [--stack-on <slug> [--at <rev>]] [--sync] [--host <name>]",
                blurb: "Create a workspace (branch + worktree), optionally seeding its agent; --host creates it on a shared_hosts machine",
            },
            CmdInfo {
                usage: "list [<repo>] [--json]",
                blurb: "List workspaces as TSV rows; --json adds status, recap, agents and cached PR",
            },
            CmdInfo {
                usage: "path <repo> <slug>",
                blurb: "Print a workspace's worktree path",
            },
            CmdInfo {
                usage: "rename <repo> <old> <new>",
                blurb: "Rename a workspace slug and its branch",
            },
            CmdInfo {
                usage: "archive <repo> <slug> [--keep-worktree] [--force-delete-branch]",
                blurb: "Archive a workspace",
            },
            CmdInfo {
                usage: "share <repo> <slug> [--restart [--json]]",
                blurb: "Convert a workspace to tmux-shared (--restart: restart its agents now)",
            },
            CmdInfo {
                usage: "unshare <repo> <slug>",
                blurb: "Convert a workspace to direct (not tmux)",
            },
            CmdInfo {
                usage: "sync on|off <repo> <slug>",
                blurb: "Keep a workspace ready to pick up on another machine; this one becomes its host",
            },
            CmdInfo {
                usage: "sync list [--json]",
                blurb: "List synced workspaces hosted here and on every shared host",
            },
            CmdInfo {
                usage: "pickup <repo> <slug> [--host <name>] [--take-over <epoch>] [--replace-edits]",
                blurb: "Continue a synced workspace on this machine, code and conversation included",
            },
            CmdInfo {
                usage: "tag add|rm <tag>... [--workspace <repo>/<slug>]",
                blurb: "Add or remove workspace tags (current workspace by default)",
            },
            CmdInfo {
                usage: "tag list [--workspace <repo>/<slug> | --all] [--json]",
                blurb: "List a workspace's tags, or every tag in use with counts",
            },
        ],
    },
    GroupInfo {
        name: "agent",
        blurb: "List, add, remove, and message agents in a workspace",
        usage: None,
        commands: &[
            CmdInfo {
                usage: "list [--workspace <repo>/<slug>] [--json]",
                blurb: "Show agents and each one's own status, here or in another workspace",
            },
            CmdInfo {
                usage: "add <kind>",
                blurb: "Attach an agent (claude|pi|hermes|codex|omp|agy)",
            },
            CmdInfo {
                usage: "remove <label>",
                blurb: "Detach a non-primary agent; its undelivered messages are discarded",
            },
            CmdInfo {
                usage: "send [--workspace <repo>/<slug> [--host <name>]] [--file <path>|-] <label|instance-id> [<message...>|-]",
                blurb: "Queue an async message to an agent here or in another workspace; prints its id. \
                        Options may also follow the label, up to the first message word",
            },
            CmdInfo {
                usage: "reply [--file <path>|-] [<msg-id>] [<message...>|-]",
                blurb: "Reply to the sender of a message (default: the latest one you received). \
                        --file may also follow the id, up to the first message word",
            },
            CmdInfo {
                usage: "messages [--sent|--all] [--undelivered] [--limit <n>] [--id <msg-id>] [--json]",
                blurb: "List your inbox (or sent / whole-workspace mail) with delivery times; --id prints one in full",
            },
            CmdInfo {
                usage: "wait [--from <sender>] [--after <msg-id>] [--timeout <secs>] [--done <agent>]",
                blurb: "Block until a message for you arrives, then print it (read-only: the dashboard still injects it)",
            },
            CmdInfo {
                usage: "whoami",
                blurb: "Print your agent label, instance id, and workspace",
            },
        ],
    },
    GroupInfo {
        name: "repo",
        blurb: "Register and configure repositories",
        usage: None,
        commands: &[
            CmdInfo {
                usage: "add <path> [--name <name>] [--prefix <prefix>]",
                blurb: "Register a repository",
            },
            CmdInfo {
                usage: "list [--json]",
                blurb: "List registered repositories",
            },
            CmdInfo {
                usage: "remove <name>",
                blurb: "Unregister a repository",
            },
            CmdInfo {
                usage: "set-prefix <name> <prefix>",
                blurb: "Set the branch prefix",
            },
            CmdInfo {
                usage: "set-base-branch <name> <ref-or-empty>",
                blurb: "Set the base branch",
            },
            CmdInfo {
                usage: "set-instructions <name> <value-or-@file>",
                blurb: "Set custom instructions",
            },
            CmdInfo {
                usage: "set-setup <name> <value-or-@file>",
                blurb: "Set the setup script",
            },
            CmdInfo {
                usage: "set-archive <name> <value-or-@file>",
                blurb: "Set the archive script",
            },
            CmdInfo {
                usage: "edit-setup <name>",
                blurb: "Edit the setup script in $EDITOR",
            },
            CmdInfo {
                usage: "edit-archive <name>",
                blurb: "Edit the archive script in $EDITOR",
            },
            CmdInfo {
                usage: "set-pinned-commands <name> <value-or-@file>",
                blurb: "Set pinned commands",
            },
            CmdInfo {
                usage: "edit-pinned-commands <name>",
                blurb: "Edit pinned commands in $EDITOR",
            },
            CmdInfo {
                usage: "set-name <name> <new-name>",
                blurb: "Rename a repository",
            },
            CmdInfo {
                usage: "set-path <name> <path>",
                blurb: "Point a repository at a new source checkout",
            },
            CmdInfo {
                usage: "set-related-repos <name> <value-or-@file>",
                blurb: "Set related repos",
            },
            CmdInfo {
                usage: "edit-related-repos <name>",
                blurb: "Edit related repos in $EDITOR",
            },
            CmdInfo {
                usage: "set-sync-include <name> <paths-or-@file>",
                blurb: "Set the ignored files (comma-separated, e.g. .env) that synced workspaces carry",
            },
        ],
    },
    GroupInfo {
        name: "config",
        blurb: "Get and set global settings",
        usage: None,
        commands: &[
            CmdInfo {
                usage: "get <key>",
                blurb: "Print a setting value",
            },
            CmdInfo {
                usage: "set <key> <value-or-@file>",
                blurb: "Set a setting",
            },
            CmdInfo {
                usage: "list",
                blurb: "List all settings",
            },
            CmdInfo {
                usage: "edit <key>",
                blurb: "Edit a setting in $EDITOR",
            },
        ],
    },
    GroupInfo {
        name: "theme",
        blurb: "Validate and scaffold the bar theme file (~/.config/wsx/theme.toml)",
        usage: None,
        commands: &[
            CmdInfo {
                usage: "check [<path>]",
                blurb: "Validate the theme file and print every error",
            },
            CmdInfo {
                usage: "path",
                blurb: "Print where wsx looks for theme.toml",
            },
            CmdInfo {
                usage: "init",
                blurb: "Write the bundled default theme.toml (refuses to overwrite)",
            },
        ],
    },
    GroupInfo {
        name: "remote",
        blurb: "Run saved remote shortcuts",
        usage: None,
        commands: &[CmdInfo {
            usage: "[<name>]",
            blurb: "List remotes, or run the named remote shortcut",
        }],
    },
    GroupInfo {
        name: "shared",
        blurb: "Inspect tmux-shared workspaces",
        usage: None,
        commands: &[CmdInfo {
            usage: "list [--json] [--all] [--only <repo>/<slug>]",
            blurb: "List shared workspaces (--all: every ready one) and their agent sessions",
        }],
    },
    GroupInfo {
        name: "setup",
        blurb: "One-off setup helpers",
        usage: None,
        commands: &[
            CmdInfo {
                usage: "install-skill",
                blurb: "Install the wsx Claude Code skill",
            },
            CmdInfo {
                usage: "waybar",
                blurb: "Install the waybar module into ~/.config/waybar",
            },
            CmdInfo {
                usage: "plasma",
                blurb: "Install the KDE Plasma 6 panel applet",
            },
            CmdInfo {
                usage: "menubar",
                blurb: "Install the SwiftBar plugin shim",
            },
        ],
    },
    GroupInfo {
        name: "status",
        blurb: "Report agent-driven workspace status",
        usage: None,
        commands: &[
            CmdInfo {
                usage: "(no command)",
                blurb: "Same as `show` (accepts its flags)",
            },
            CmdInfo {
                usage: "set <working|waiting|blocked|done> [--message <text>] [<recap flags>]",
                blurb: "Set this agent's status (model push path); accepts the same \
                        --goal/--state/--next[-short] flags as `recap set` to update both at once",
            },
            CmdInfo {
                usage: "clear",
                blurb: "Clear status (from an agent: its own; from a shell: every agent's)",
            },
            CmdInfo {
                usage: "show [--workspace <repo>/<slug>] [--json]",
                blurb: "Print the workspace status and each agent's, here or in another workspace",
            },
            CmdInfo {
                usage: "from-hook [--agent <kind>]",
                blurb: "Parse hook JSON from stdin and update status",
            },
        ],
    },
    GroupInfo {
        name: "recap",
        blurb: "Maintain the agent-authored workspace recap",
        usage: None,
        commands: &[
            CmdInfo {
                usage: "set [--goal|--state|--next <text>] [--goal-short|--state-short|--next-short <text>]",
                blurb: "Update recap fields (partial; at least one flag). *-short: keyword \
                        distillation for the dashboard row — identifiers, ticket/PR numbers, \
                        no filler (e.g. \"Audit V2 invoices, CV-04964, bug from #2835\")",
            },
            CmdInfo {
                usage: "[show] [--workspace <repo>/<slug>] [--json]",
                blurb: "Print the recap, here or in another workspace (bare `recap` = show)",
            },
            CmdInfo {
                usage: "clear",
                blurb: "Delete the recap",
            },
        ],
    },
    GroupInfo {
        name: "series",
        blurb: "The numbered chain of workspaces a feature ships through (joined via `workspace create --continues`)",
        usage: None,
        commands: &[
            CmdInfo {
                usage: "[show] [--workspace <repo>/<slug>] [--json]",
                blurb: "Print the series' title and parts, here or in another workspace (bare `series` = show)",
            },
            CmdInfo {
                usage: "title <text> [--workspace <repo>/<slug>]",
                blurb: "Name the feature the series builds (empty text clears it)",
            },
        ],
    },
    GroupInfo {
        name: "stack",
        blurb: "Stacked-PR layers (created with workspace create --stack-on)",
        usage: None,
        commands: &[CmdInfo {
            usage: "restack [--workspace <repo>/<slug>]",
            blurb: "Rebase this layer onto its new base after the layer below merges or changes",
        }],
    },
    GroupInfo {
        name: "context",
        blurb: "Workspace context digest for editor-hosted agents",
        usage: None,
        commands: &[
            CmdInfo {
                usage: "show [--workspace <repo>/<slug>]",
                blurb: "Print the digest (branch, agents, status, recap, recent commits, \
                        primary agent's last message, instructions for an external agent)",
            },
            CmdInfo {
                usage: "write",
                blurb: "Write the digest to <state>/wsx/context/<repo>/<workspace>.md and print the path",
            },
        ],
    },
    GroupInfo {
        name: "waybar",
        blurb: "Linux waybar status module and workspace jumper",
        usage: None,
        commands: &[
            CmdInfo {
                usage: "status",
                blurb: "Print waybar JSON for the custom module",
            },
            CmdInfo {
                usage: "menu",
                blurb: "Pick a workspace in a menu and jump to it",
            },
            CmdInfo {
                usage: "jump <repo> <slug>",
                blurb: "Select the workspace in a running TUI, or launch one",
            },
            CmdInfo {
                usage: "menu-entries [--json]",
                blurb: "Print walker/elephant menu entries as JSON",
            },
            CmdInfo {
                usage: "refresh-prs",
                blurb: "Refresh the cached PR state for all workspaces",
            },
        ],
    },
    GroupInfo {
        name: "desktop",
        blurb: "Desktop-neutral workspace status and jump, for panel widgets",
        usage: None,
        commands: &[
            CmdInfo {
                usage: "status",
                blurb: "Print the workspace count, most urgent status, tooltip and rows as JSON",
            },
            CmdInfo {
                usage: "jump <repo> <slug>",
                blurb: "Select the workspace in a running TUI and raise its window, or launch one",
            },
        ],
    },
    GroupInfo {
        name: "menubar",
        blurb: "macOS menubar (SwiftBar) status module and workspace jumper",
        usage: None,
        commands: &[
            CmdInfo {
                usage: "plugin",
                blurb: "Print the SwiftBar plugin document",
            },
            CmdInfo {
                usage: "jump <repo> <slug>",
                blurb: "Select the workspace in a running TUI, or launch one",
            },
            CmdInfo {
                usage: "copy-path <repo> <slug>",
                blurb: "Copy the workspace's worktree path to the clipboard",
            },
            CmdInfo {
                usage: "refresh",
                blurb: "Refresh cached git/PR indicators for all workspaces",
            },
        ],
    },
];

pub fn group_name(s: &str) -> Option<&'static str> {
    GROUPS.iter().map(|g| g.name).find(|&n| n == s)
}
