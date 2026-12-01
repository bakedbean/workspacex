//! Carrying out what a built-in detail module's action asks for: see
//! [`ModuleEffect`].

use super::{App, SharedApp};
use crate::ui::detail_modules::{BarTarget, ModuleEffect};

/// Run `effect`, asked for by a module in `target`'s bar.
pub(crate) fn run(_app: &mut App, _shared: &SharedApp, _target: BarTarget, _effect: ModuleEffect) {}
