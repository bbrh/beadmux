//! The interface suits a fake transport behind `dyn Transport`.

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beadmux_bridge::config::{GuestDirectory, Machine, Target, load};
use beadmux_bridge::transport::{
    GuestProgram, LimitsFrom, OpenError, RunsFrom, StatusError, StatusLimits, StatusReply,
    Transport,
};

/// Replies to the target `up`. Each other target gives no reply.
struct Fake;

#[async_trait]
impl Transport for Fake {
    async fn status(
        &self,
        target: &Target,
        _: RunsFrom,
        limits: StatusLimits,
    ) -> Result<StatusReply, StatusError> {
        if target.name.as_str() == "up" {
            return Ok(StatusReply {
                agents: b"[]".to_vec(),
                beads: Err(StatusError::TimedOut),
                runs: Err(StatusError::TimedOut),
            });
        }
        tokio::time::timeout(limits.timeout, std::future::pending())
            .await
            .map_err(|_| StatusError::TimedOut)
    }

    async fn resources(
        &self,
        _: &Machine,
        _: &[GuestDirectory],
        _: StatusLimits,
    ) -> Result<Vec<u8>, StatusError> {
        unreachable!("the test asks for no resources")
    }

    async fn capacity(
        &self,
        _: &Machine,
        _: &[GuestDirectory],
        _: LimitsFrom,
        _: StatusLimits,
    ) -> Result<Vec<u8>, StatusError> {
        unreachable!("the test asks for no limits")
    }

    async fn open(&self, target: &Target, program: GuestProgram) -> Result<(), OpenError> {
        match program {
            GuestProgram::Shell => Ok(()),
            GuestProgram::Bdm => Err(OpenError::CommandFailed {
                code: Some(127),
                reason: format!("no bdm on {}", target.machine),
            }),
        }
    }
}

fn targets() -> Vec<Target> {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("config.toml");
    let entry = |name| {
        format!("[targets.{name}]\ntransport = \"orb\"\nmachine = \"vm\"\ndirectory = \"/p\"\n")
    };
    fs::write(&path, entry("hung") + &entry("up")).expect("write the file");
    load(&path).expect("good targets")
}

#[tokio::test(start_paused = true)]
async fn a_hung_target_does_not_delay_a_healthy_one() {
    let transport: Arc<dyn Transport> = Arc::new(Fake);
    let limits = StatusLimits {
        timeout: Duration::from_secs(3),
        ..StatusLimits::default()
    };
    let mut requests = targets().into_iter().map(|target| {
        let transport = Arc::clone(&transport);
        tokio::spawn(async move { transport.status(&target, RunsFrom::Any, limits).await })
    });
    let (hung, up) = (requests.next().unwrap(), requests.next().unwrap());

    let reply = up.await.unwrap().expect("a reply");
    assert_eq!(reply.agents, b"[]");
    assert!(!hung.is_finished());
    assert_eq!(hung.await.unwrap(), Err(StatusError::TimedOut));
}

#[tokio::test]
async fn an_interactive_failure_has_a_useful_text() {
    let transport: &dyn Transport = &Fake;
    let target = &targets()[0];
    assert_eq!(transport.open(target, GuestProgram::Shell).await, Ok(()));
    let err = transport.open(target, GuestProgram::Bdm).await.unwrap_err();
    assert_eq!(
        err.to_string(),
        "the command in the guest failed: no bdm on vm"
    );
}
