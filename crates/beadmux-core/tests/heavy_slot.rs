//! The heavy slot after the drop in `bdm`. This is the only test of its
//! process, so no child of another test can inherit the slot.

use std::process::{Command, Stdio};
use std::time::Duration;

use beadmux_core::Paths;
use beadmux_core::config::HeavyConfig;
use beadmux_core::heavy::{self, Slot, Step, Waiter};
use beadmux_testutil::until_free;

#[test]
fn the_command_keeps_the_slot_after_the_drop() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
    let limits = HeavyConfig::default();
    heavy::prepare(&paths, &limits).expect("slot files");
    let take = || -> Option<Slot> {
        let mut waiter = Waiter::new(&paths, limits.clone(), Duration::ZERO, || None);
        match waiter.step().expect("a look at the slot") {
            Step::Ready(slot) => Some(slot),
            _ => None,
        }
    };

    // Without a command, the drop releases the slot at once.
    let mut slot = take().expect("a free slot");
    let missing = slot.spawn(&mut Command::new("/bdm-no-such-program"));
    assert!(missing.is_err());
    drop(slot);

    let mut slot = take().expect("a free slot after a failed start");
    // `cat` runs until its input closes.
    let mut command = Command::new("cat");
    command.stdin(Stdio::piped()).stdout(Stdio::null());
    let mut child = slot.spawn(&mut command).expect("cat");
    assert!(take().is_none());
    drop(slot);
    assert!(take().is_none(), "the command lost its slot");
    drop(child.stdin.take());
    assert!(child.wait().expect("the end of cat").success());
    until_free(take);
}
