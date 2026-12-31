//! Focus and tree selection for the Deployments panel.

use beadmux_beads::BeadId;
use beadmux_core::deployments::Environment;
use beadmux_core::pr_list;
use beadmux_core::usage::Feature;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{App, Cmd, Level, Panel, review_key};

impl App {
    /// A key on the Deployments row. Returns false for a key that the
    /// panel does not use.
    pub(super) fn on_deployments_key(&mut self, key: KeyEvent, cmds: &mut Vec<Cmd>) -> bool {
        // `Shift` with a left or right arrow is a key of the tree.
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let key = key.code;
        if !self.deployments.focus {
            if key != KeyCode::Enter {
                return false;
            }
            self.show_right_panel();
            self.open_deployments(None);
            return true;
        }
        match key {
            KeyCode::Char('j') | KeyCode::Down => self.move_deployment(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_deployment(-1),
            KeyCode::Left | KeyCode::Right if shift => return false,
            KeyCode::Char('h') | KeyCode::Left => self.set_deployments_section(false),
            KeyCode::Char('l') | KeyCode::Right => self.set_deployments_section(true),
            KeyCode::Char(' ') => self.toggle_deployments_section(),
            KeyCode::Enter if self.deployments_heading() => self.toggle_deployments_section(),
            KeyCode::Enter => self.open_deployment(),
            KeyCode::Char('y') => self.copy_deployment_url(true, cmds),
            KeyCode::Char('Y') => self.copy_deployment_url(false, cmds),
            KeyCode::Esc => self.end_deployments_focus(),
            _ => return false,
        }
        true
    }

    /// `Esc` or the exit key in the focus: the keys go to the tree again.
    /// In a one-panel layout, the tree panel shows again.
    pub(super) fn end_deployments_focus(&mut self) {
        self.deployments.focus = false;
        if self.one_panel() {
            self.panel = Panel::Tree;
        }
    }

    /// The bead of a branch, with the branch rules of the pull requests
    /// (ARCHITECTURE 8.16): the bead of the session record with that
    /// branch, else the bead of the branch name. `None` for a bead that
    /// the snapshot does not have.
    fn branch_bead(&self, branch: &str) -> Option<BeadId> {
        let tree = self.tree.as_ref()?;
        let lookup = |part: &str| tree.bead(&BeadId::from(part)).map(|bead| bead.id.as_str());
        let id = BeadId::from(pr_list::linked_bead(branch, &self.sessions, lookup)?);
        tree.bead(&id).is_some().then_some(id)
    }

    /// `Enter` on a deployment: selects the bead of the branch of the
    /// highlighted deployment in the tree. Without a bead, it selects the
    /// row of the pull request of the deployment. A message tells why the
    /// selection does not change, and the panel keeps the focus.
    fn open_deployment(&mut self) {
        let Some(deployment) = self.highlighted_deployment() else {
            return;
        };
        let pull_request = deployment.pull_request;
        let bead = deployment
            .branch
            .as_deref()
            .and_then(|branch| self.branch_bead(branch));
        let row_key = match (bead, pull_request) {
            (Some(id), _) => {
                if !self.show_bead(&id) {
                    return;
                }
                id
            }
            (None, Some(number)) if self.pr_items().iter().any(|pr| pr.number() == number) => {
                review_key(number)
            }
            (None, Some(number)) => {
                let text =
                    format!("The deployment has no bead, and pull request #{number} has no row.");
                self.flash(Level::Info, text);
                return;
            }
            (None, None) => {
                let text = "The deployment has no bead and no pull request.";
                self.flash(Level::Info, text);
                return;
            }
        };
        self.end_deployments_focus();
        self.select_row_key(&row_key);
        self.used(Feature::DeploymentsSelect);
    }

    /// `y` and `Y` on a deployment: copies its URL. With `of_branch`, a
    /// deployment of the preview environment gives the URL of its branch
    /// when it has one.
    fn copy_deployment_url(&mut self, of_branch: bool, cmds: &mut Vec<Cmd>) {
        let Some(deployment) = self.highlighted_deployment() else {
            return;
        };
        let branch_url = deployment
            .branch_url
            .as_ref()
            .filter(|_| of_branch && deployment.environment == Environment::Preview);
        let text = branch_url.unwrap_or(&deployment.url).clone();
        if text.is_empty() {
            self.flash(Level::Info, "The deployment has no URL.");
            return;
        }
        cmds.push(Cmd::Copy {
            label: text.clone(),
            text,
            feature: Feature::DeploymentsCopyUrl,
        });
    }
}
