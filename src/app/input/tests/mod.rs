//! Tests for `crate::app::input`.
//!
//! Split to mirror the production modules: a test for `input::mouse`
//! lives in `tests::mouse`. `common` holds the shared fixtures.
//!
//! Glob-imports the parent so each submodule's `use super::*;` cascades
//! to input's items (App, the handlers, crossterm types).

use super::*;
use crate::app::{SelectionTarget, attach_workspace};
use crate::ui::split::SplitDirection;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

mod agents;
mod attached_wheel_forwarding;
mod changed_files;
mod common;
mod confirm_quit;
mod ctrl_d_suppression;
mod ctrl_x_shift_d;
mod ctrl_z_suppression;
mod dashboard;
mod detail_bar_column_resize;
mod detail_bar_focus;
mod detail_bar_layout;
mod detail_bar_resize;
mod detail_module_focus;
mod detail_scroll;
mod global_settings;
mod hide_rules;
mod keys;
mod leader;
mod leader_view_transition;
mod module_open;
mod mouse;
mod new_workspace_notice;
mod open_pr;
mod panel;
mod pm_pane;
mod process_command;
mod prompt_tag;
mod remote;
mod rename_modal;
mod repo_focus;
mod restore_layout;
mod setup_log_modal;
mod side_panel;
mod sort_mode;
mod spawn;
mod status_filter;
mod unused_repos;
mod updates_panel;
mod workspace_lifecycle;
mod workspace_tags;
