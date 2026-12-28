//! The lock of the project root (ARCHITECTURE 8.29): `U` unlocks a project
//! session, and `F` shows the request of an agent for `git pull --ff-only`.
//! A request opens no dialog by itself, so a key for the agent or the tree
//! never approves it.

use beadmux_core::LockState;
use beadmux_core::root_pull::RootPullOffer;
use crossterm::event::KeyCode;

use super::{App, Cmd, Level, Overlay};

impl App {
    /// True when `U` can unlock the selected session: an exited project
    /// session, or a live one with the lock.
    pub fn can_unlock(&self) -> bool {
        self.selected_session().is_some_and(|view| {
            let locked = view.session.root_lock == Some(LockState::Locked);
            view.session.is_project() && (locked || !view.is_live())
        })
    }

    /// `U`: asks before the selected project session runs without the lock.
    pub(super) fn confirm_unlock(&mut self) {
        if !self.require_tmux() {
            return;
        }
        let Some(view) = self
            .selected_session()
            .filter(|view| view.session.is_project())
        else {
            self.flash(Level::Info, "Select a project session to unlock it.");
            return;
        };
        let (name, live) = (view.session.name.clone(), view.is_live());
        if self.can_unlock() {
            self.overlay = Some(Overlay::ConfirmUnlock { name, live });
        } else {
            self.flash(Level::Info, format!("{name} runs without the lock."));
        }
    }

    pub(super) fn on_unlock_key(
        &mut self,
        name: String,
        live: bool,
        key: KeyCode,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        match key {
            KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                self.show_agent();
                self.flash(Level::Info, format!("Unlocking {name}…"));
                let size = self.pane_size();
                cmds.push(Cmd::UnlockSession { name, size });
                None
            }
            KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => None,
            _ => Some(Overlay::ConfirmUnlock { name, live }),
        }
    }

    /// `F`: shows the request for a pull of the project root.
    pub(super) fn open_root_pull(&mut self) {
        match &self.root_pull {
            Some(offer) => {
                self.overlay = Some(Overlay::ConfirmRootPull(Box::new(offer.clone())));
            }
            None => self.flash(Level::Info, "No agent asks for a pull of the project root."),
        }
    }

    /// Only `y` approves. Enter does nothing, because the approval runs a
    /// command outside the lock. Esc keeps the request.
    pub(super) fn on_root_pull_key(
        &mut self,
        offer: Box<RootPullOffer>,
        key: KeyCode,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        match key {
            KeyCode::Char('y' | 'Y') if offer.state.is_ok() => {
                self.flash(Level::Info, "Pulling the project root…");
                cmds.push(Cmd::ApproveRootPull(offer));
                None
            }
            KeyCode::Char('n' | 'N') => {
                cmds.push(Cmd::RefuseRootPull(offer));
                None
            }
            KeyCode::Char('q') | KeyCode::Esc => None,
            _ => Some(Overlay::ConfirmRootPull(offer)),
        }
    }

    /// The request that waits now changed. An open dialog of a request that
    /// ended closes.
    pub(super) fn on_root_pull(&mut self, offer: Option<RootPullOffer>, cmds: &mut Vec<Cmd>) {
        let id = |offer: &RootPullOffer| offer.request.id;
        let new = offer.as_ref().map(id);
        if let Some(Overlay::ConfirmRootPull(shown)) = &self.overlay
            && Some(shown.request.id) != new
        {
            self.overlay = None;
            self.flash(Level::Info, "The request for the pull ended.");
        }
        let is_news = new.is_some() && new != self.root_pull.as_ref().map(id);
        self.root_pull = offer;
        if !is_news {
            return;
        }
        let text = "An agent asks for git pull --ff-only in the project root.";
        if self.ui.bell_on_waiting {
            cmds.push(Cmd::Bell);
        }
        if self.ui.desktop_notify {
            cmds.push(Cmd::Notify {
                title: self.notification_title(),
                body: text.to_owned(),
            });
        }
        self.notice(Level::Warn, format!("{text} Press F."));
    }
}
