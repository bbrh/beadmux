//! The send of an excerpt to one agent session.
//!
//! The operator reads a preview with the name of the recipient before the
//! confirmation. Between the preview and the send, the session can change:
//! it can exit, a new session can take its name, the operator can resume
//! it, or the agent can show a dialog. [`send_excerpt`] checks the session
//! again and sends nothing when it is not the idle session of the preview.
//!
//! The send is [`Runtime::send_prompt`]: it sends only to an idle session,
//! so a share never answers a dialog of an agent.

use std::path::PathBuf;

use chrono::{DateTime, Utc};

use crate::error::{CoreError, Result};
use crate::runtime::{Runtime, SessionView};
use crate::session::model::{AgentSession, AgentStatus};

/// The agent session that the operator saw in the preview of a share: its
/// name and the values that tell one run of the name from another run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipient {
    name: String,
    bead_id: String,
    workdir: PathBuf,
    created_at: DateTime<Utc>,
    resumed_at: Option<DateTime<Utc>>,
}

impl Recipient {
    /// The recipient for the preview. A session that is not idle gives
    /// [`CoreError::SessionNotIdle`], so the operator gets the reason
    /// before the confirmation.
    pub fn of(view: &SessionView) -> Result<Recipient> {
        if view.status != AgentStatus::Idle {
            return Err(CoreError::SessionNotIdle {
                name: view.session.name.clone(),
                status: view.status,
            });
        }
        Ok(Self::run_of(&view.session))
    }

    fn run_of(session: &AgentSession) -> Recipient {
        Recipient {
            name: session.name.clone(),
            bead_id: session.bead_id.clone(),
            workdir: session.workdir.clone(),
            created_at: session.created_at,
            resumed_at: session.resumed_at,
        }
    }

    /// The session name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The bead of the session. Empty for a project session.
    pub fn bead_id(&self) -> &str {
        &self.bead_id
    }
}

/// Why a share did not go to its recipient. In each case, the pane of the
/// session got no key.
#[derive(Debug, thiserror::Error)]
pub enum ShareError {
    /// No session has the name of the recipient now.
    #[error("the agent session {0} does not exist now. bdm sent nothing")]
    Gone(String),
    /// The name now belongs to another run: a new session took the name,
    /// or the session started again.
    #[error(
        "the agent session {0} is not the session of the preview: it started again after the \
         preview. bdm sent nothing. Make the share again"
    )]
    Changed(String),
    /// The session is not idle, or the runtime failed.
    #[error(transparent)]
    Core(#[from] CoreError),
}

/// Sends `message`, the text of [`super::excerpt::Excerpt::message`], to
/// `recipient`. The function first reads the status of the session again.
/// It sends only when the session is the run of the preview and is idle.
pub async fn send_excerpt(
    runtime: &Runtime,
    recipient: &Recipient,
    message: &str,
) -> std::result::Result<(), ShareError> {
    deliver(runtime, recipient, message).await
}

/// What a share needs from the agent runtime.
pub(crate) trait Sessions {
    /// The session with the name `name`, after a new status check.
    async fn current(&self, name: &str) -> Result<Option<SessionView>>;
    /// Sends `text` to the idle session `name`.
    async fn send(&self, name: &str, text: &str) -> Result<()>;
}

impl Sessions for Runtime {
    async fn current(&self, name: &str) -> Result<Option<SessionView>> {
        self.refresh().await?;
        // `find_session` accepts a bead id too. A share needs the name.
        Ok(self
            .find_session(name)
            .filter(|view| view.session.name == name))
    }

    async fn send(&self, name: &str, text: &str) -> Result<()> {
        self.send_prompt(name, text).await
    }
}

async fn deliver<S: Sessions>(
    sessions: &S,
    recipient: &Recipient,
    message: &str,
) -> std::result::Result<(), ShareError> {
    let name = recipient.name();
    let Some(view) = sessions.current(name).await? else {
        return Err(ShareError::Gone(name.to_owned()));
    };
    if Recipient::run_of(&view.session) != *recipient {
        return Err(ShareError::Changed(name.to_owned()));
    }
    // The same error as before the preview, for example for a dialog.
    Recipient::of(&view)?;
    sessions.send(name, message).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::catalog::tests::record;
    use super::*;
    use chrono::Duration;
    use std::path::Path;
    use std::sync::Mutex;

    /// The session of the name `bdm-x-2` at the send, and the texts that
    /// the pane got.
    struct Fake {
        now: Option<SessionView>,
        sent: Mutex<Vec<(String, String)>>,
    }

    impl Fake {
        fn new(now: Option<SessionView>) -> Fake {
            Fake {
                now,
                sent: Mutex::new(Vec::new()),
            }
        }

        fn sent(&self) -> Vec<(String, String)> {
            self.sent.lock().unwrap().clone()
        }
    }

    impl Sessions for Fake {
        async fn current(&self, name: &str) -> Result<Option<SessionView>> {
            Ok(self.now.clone().filter(|view| view.session.name == name))
        }

        async fn send(&self, name: &str, text: &str) -> Result<()> {
            self.sent
                .lock()
                .unwrap()
                .push((name.to_owned(), text.to_owned()));
            Ok(())
        }
    }

    fn view(status: AgentStatus) -> SessionView {
        let session = record("bdm-x-2", "x-2", Path::new("/src/app"), Some("id-1"));
        SessionView {
            last_activity: session.created_at,
            session,
            status,
            attached: false,
            worktree_state: None,
            root_changes: None,
            pane_title: None,
        }
    }

    const MESSAGE: &str = "The operator shares an excerpt\n\n> a line\n\nEnd of the excerpt.";

    #[tokio::test]
    async fn the_idle_session_of_the_preview_gets_exactly_the_text() {
        let previewed = view(AgentStatus::Idle);
        let recipient = Recipient::of(&previewed).unwrap();
        assert_eq!(recipient.name(), "bdm-x-2");
        assert_eq!(recipient.bead_id(), "x-2");
        let fake = Fake::new(Some(previewed));
        deliver(&fake, &recipient, MESSAGE).await.unwrap();
        assert_eq!(fake.sent(), [("bdm-x-2".to_owned(), MESSAGE.to_owned())]);
    }

    #[test]
    fn a_session_that_is_not_idle_is_no_recipient() {
        let statuses = [
            AgentStatus::Starting,
            AgentStatus::Running,
            AgentStatus::Waiting,
            AgentStatus::Unknown,
            AgentStatus::Exited { code: Some(0) },
        ];
        for status in statuses {
            let err = Recipient::of(&view(status)).unwrap_err();
            assert!(
                matches!(err, CoreError::SessionNotIdle { .. }),
                "{status:?}: {err}"
            );
        }
        let err = Recipient::of(&view(AgentStatus::Waiting)).unwrap_err();
        assert!(
            err.to_string()
                .contains("Only the operator answers a dialog, so bdm sends no prompt"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn a_replaced_session_and_a_resumed_session_get_nothing() {
        let previewed = view(AgentStatus::Idle);
        let recipient = Recipient::of(&previewed).unwrap();

        // A new session took the name: it has another start time.
        let mut replaced = previewed.clone();
        replaced.session.created_at += Duration::seconds(90);
        // The operator resumed the session after the preview.
        let mut resumed = previewed.clone();
        resumed.session.resumed_at = Some(previewed.session.created_at + Duration::seconds(90));
        // The name now belongs to a session of another bead.
        let mut other_bead = previewed.clone();
        other_bead.session.bead_id = "y-9".to_owned();
        let mut other_dir = previewed.clone();
        other_dir.session.workdir = PathBuf::from("/src/another");
        for changed in [replaced, resumed, other_bead, other_dir] {
            let fake = Fake::new(Some(changed));
            let err = deliver(&fake, &recipient, MESSAGE).await.unwrap_err();
            assert!(matches!(&err, ShareError::Changed(name) if name == "bdm-x-2"));
            assert_eq!(
                err.to_string(),
                "the agent session bdm-x-2 is not the session of the preview: it started again \
                 after the preview. bdm sent nothing. Make the share again"
            );
            assert!(fake.sent().is_empty());
        }
    }

    #[tokio::test]
    async fn a_session_that_is_gone_or_not_idle_at_the_send_gets_nothing() {
        let previewed = view(AgentStatus::Idle);
        let recipient = Recipient::of(&previewed).unwrap();

        let fake = Fake::new(None);
        let err = deliver(&fake, &recipient, MESSAGE).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "the agent session bdm-x-2 does not exist now. bdm sent nothing"
        );
        assert!(fake.sent().is_empty());

        // The agent shows a dialog, works, or exited after the preview.
        let statuses = [
            AgentStatus::Waiting,
            AgentStatus::Running,
            AgentStatus::Exited { code: None },
        ];
        for status in statuses {
            let fake = Fake::new(Some(view(status)));
            let err = deliver(&fake, &recipient, MESSAGE).await.unwrap_err();
            assert!(
                matches!(
                    err,
                    ShareError::Core(CoreError::SessionNotIdle { status: s, .. }) if s == status
                ),
                "{status:?}"
            );
            assert!(fake.sent().is_empty(), "{status:?}");
        }
    }
}
