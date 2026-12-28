//! Keys of `Modal::Sync`; `app::pickup` does the work.

use crate::app::pickup::How;
use crate::app::{App, SharedApp};
use crate::error::Result;
use crate::ui::modal::Modal;
use crate::ui::modal::sync_prompt::{Stage, SyncPrompt};
use crossterm::event::{KeyCode, KeyEvent};

pub(super) async fn sync(
    app: &mut App,
    shared: &SharedApp,
    k: KeyEvent,
    prompt: SyncPrompt,
) -> Result<()> {
    let SyncPrompt { subject, stage } = &prompt;
    if matches!(k.code, KeyCode::Esc) {
        app.dismiss_sync_job(&prompt);
        return Ok(());
    }
    if prompt.is_busy() {
        return Ok(());
    }
    if matches!(k.code, KeyCode::Char('n')) {
        app.modal = None;
        return Ok(());
    }
    let subject = subject.clone();
    match (stage, k.code) {
        (Stage::Ask(_), KeyCode::Char('y')) => app.pick_up(subject, How::default()),
        (Stage::Ask(s), KeyCode::Char('w')) if s.mid_turn() => {
            let how = How {
                wait_for_turn: true,
                ..How::default()
            };
            app.pick_up(subject, how);
        }
        (Stage::NoAnswer { wait_for_turn, .. }, KeyCode::Char('w')) => {
            let how = How {
                wait_for_turn: *wait_for_turn,
                ..How::default()
            };
            app.pick_up(subject, how);
        }
        // At the epoch that was shown: if another machine picked it up since,
        // the host refuses.
        (Stage::NoAnswer { why, .. }, KeyCode::Char('t')) => {
            let how = How {
                take_over: Some(why.epoch),
                ..How::default()
            };
            app.pick_up(subject, how);
        }
        (
            Stage::Edited {
                take_over,
                wait_for_turn,
                ..
            },
            KeyCode::Char('r'),
        ) => {
            let how = How {
                take_over: *take_over,
                wait_for_turn: *wait_for_turn,
                replace_edits: true,
            };
            app.pick_up(subject, how);
        }
        (Stage::Stale { .. }, KeyCode::Char('y')) => {
            app.modal = None;
            if let Some(id) = subject.workspace
                && !app.in_flight.contains_key(&id)
            {
                // The question was asked and answered here.
                app.modal = Some(Modal::ConfirmArchive {
                    workspace_id: id,
                    name: subject.name,
                    back_to: None,
                });
                super::workspace::confirm_archive(app, shared, k, id).await?;
            }
        }
        (Stage::ConfirmOn, KeyCode::Char('y')) => app.switch_sync(subject, true),
        (Stage::ConfirmOff { .. }, KeyCode::Char('y')) => app.switch_sync(subject, false),
        (Stage::Report(_), KeyCode::Enter) => app.modal = None,
        _ => {}
    }
    Ok(())
}
