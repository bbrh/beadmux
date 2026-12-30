#!/usr/bin/env python3
"""Prototype of a cooperative machine pool (bdd-k2u). Not a part of bdm.

pool.py status
pool.py run   [options] -- <command>   one heavy command in a shared slot
pool.py start [options] -- <command>   memory reservation around a start

The locks are flock locks on open files. The kernel releases them when the
last copy of the open file closes, thus no record needs a cleanup.
A test sets POOL_FAKE_HEADROOM to a file with the headroom in MiB.
Exit code 75: held. The command did not run.
"""
import argparse, fcntl, json, os, signal, subprocess, sys, time
from pathlib import Path

HELD = 75
CGROUP = Path("/sys/fs/cgroup")
MIB = 1 << 20


def cgroup_int(directory, name):
    try:
        text = (directory / name).read_text().strip()
    except OSError:
        return None
    return None if text == "max" else int(text)


def snapshot():
    """The smallest headroom of the guest and of each visible cgroup level."""
    info = {}
    for line in Path("/proc/meminfo").read_text().splitlines():
        key, value = line.split(":")
        info[key] = int(value.split()[0]) * 1024
    out = {"vm_total_mib": info["MemTotal"] // MIB,
           "vm_available_mib": info["MemAvailable"] // MIB}
    rooms = [("vm", info["MemAvailable"])]
    leaf = Path("/proc/self/cgroup").read_text().strip().split("::")[-1].lstrip("/")
    level = CGROUP / leaf
    while True:
        limit = cgroup_int(level, "memory.max")
        used = cgroup_int(level, "memory.current")
        if limit is not None and used is not None:
            stat = dict(l.split() for l in (level / "memory.stat").read_text().splitlines())
            # File pages leave without swap. Shared memory (tmpfs) does not.
            cache = int(stat["inactive_file"]) + int(stat["active_file"])
            rooms.append((str(level), limit - used + cache))
            out["cgroup_limit_mib"] = limit // MIB
            out["cgroup_used_mib"] = used // MIB
            out["swap_used_mib"] = (cgroup_int(level, "memory.swap.current") or 0) // MIB
            swap = cgroup_int(level, "memory.swap.max")
            out["swap_limit_mib"] = None if swap is None else swap // MIB
        if level == CGROUP:
            break
        level = level.parent
    scope, room = min(rooms, key=lambda r: r[1])
    out["headroom_mib"], out["scope"] = room // MIB, scope
    return out


def headroom():
    fake = os.environ.get("POOL_FAKE_HEADROOM")
    return int(Path(fake).read_text()) if fake else snapshot()["headroom_mib"]


def open_lock(path, write=False):
    # A read-only open is sufficient for flock. Thus a sandbox needs no write
    # access to a slot file that the host made before.
    try:
        return os.open(path, os.O_RDWR if write else os.O_RDONLY)
    except FileNotFoundError:
        return os.open(path, os.O_RDWR | os.O_CREAT, 0o644)


def try_lock(fd):
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return True
    except BlockingIOError:
        return False


def take_slot(directory, slots):
    for number in range(slots):
        fd = open_lock(directory / f"heavy-{number}")
        if try_lock(fd):
            return fd
        os.close(fd)
    return None


def run(args):
    if os.environ.get("POOL_HELD"):  # A script in the slot calls the pool again.
        return subprocess.call(args.command)
    directory = Path(args.dir)
    begin, slot, said = time.monotonic(), None, None
    while True:
        slot = slot if slot is not None else take_slot(directory, args.slots)
        # The memory test comes after the slot, at each wake.
        room = headroom()
        if slot is None:
            reason = f"all {args.slots} heavy slots are in use"
        elif room < args.reserve + args.need:
            reason = f"headroom {room} MiB, needs {args.reserve} + {args.need} MiB"
        else:
            break
        if reason != said:
            print(f"pool: held: {reason}", file=sys.stderr, flush=True)
            said = reason
        if time.monotonic() - begin >= args.wait:
            print("pool: not run, try again later", file=sys.stderr)
            return HELD
        time.sleep(args.poll)
    waited = time.monotonic() - begin
    env = dict(os.environ, POOL_HELD="1")
    env.setdefault("CARGO_BUILD_JOBS", str(args.jobs))
    env.setdefault("RUST_TEST_THREADS", str(args.jobs))

    def prepare():
        # No privilege is necessary to become a more probable OOM victim.
        Path("/proc/self/oom_score_adj").write_text(str(args.oom))
        os.nice(args.nice)

    # The child gets the slot too. The slot stays in use while a descendant
    # has it, also when this wrapper gets SIGKILL.
    child = subprocess.Popen(args.command, env=env, preexec_fn=prepare,
                             pass_fds=[slot], start_new_session=True)

    def forward(number, _frame):
        try:
            os.killpg(child.pid, number)
        except ProcessLookupError:
            pass

    for number in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(number, forward)
    code = child.wait()
    forward(signal.SIGKILL, None)  # A background child does not keep the slot.
    print(f"pool: waited {waited:.1f} s, exit {code}", file=sys.stderr)
    return code if code >= 0 else 128 - code


def reserved(directory):
    """The sum of the reservations whose owner still has the lock."""
    total = 0
    for path in directory.glob("start-*"):
        fd = os.open(path, os.O_RDWR)
        if try_lock(fd):
            path.unlink(missing_ok=True)
        else:
            total += int(os.pread(fd, 32, 0) or 0)
        os.close(fd)
    return total


def start(args):
    """One step under one lock: count, compare, reserve. Then the command
    (claim and launch) runs. A held start runs nothing."""
    directory = Path(args.dir)
    admission = open_lock(directory / "admission", write=True)
    fcntl.flock(admission, fcntl.LOCK_EX)
    room, other = headroom(), reserved(directory)
    if room - other < args.reserve + args.need:
        print(f"pool: held: headroom {room} MiB, reserved {other} MiB, "
              f"needs {args.reserve} + {args.need} MiB", file=sys.stderr)
        return HELD
    path = directory / f"start-{time.time_ns()}-{os.urandom(4).hex()}"
    mine = os.open(path, os.O_RDWR | os.O_CREAT | os.O_EXCL, 0o644)
    fcntl.flock(mine, fcntl.LOCK_EX)
    os.pwrite(mine, str(args.need).encode(), 0)
    os.close(admission)
    try:
        code = subprocess.call(args.command)
        # Keep the reservation until the memory of the new process shows in
        # the headroom. After that, only the headroom counts it.
        time.sleep(args.settle)
        return code
    finally:
        path.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--dir", default=os.environ.get("POOL_DIR"))
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("status")
    for name in ("run", "start"):
        p = sub.add_parser(name)
        p.add_argument("--reserve", type=int, default=1024, help="MiB")
        p.add_argument("--need", type=int, default=4608 if name == "run" else 512, help="MiB")
        p.add_argument("--slots", type=int, default=1)
        p.add_argument("--wait", type=float, default=90, help="seconds")
        p.add_argument("--poll", type=float, default=0.5)
        p.add_argument("--jobs", type=int, default=4)
        p.add_argument("--oom", type=int, default=500)
        p.add_argument("--nice", type=int, default=10)
        p.add_argument("--settle", type=float, default=0)
        p.add_argument("command", nargs="+")
    args = parser.parse_args()
    if args.action == "status":
        print(json.dumps(snapshot(), indent=2))
        return 0
    if not args.dir:
        parser.error("give --dir or POOL_DIR")
    Path(args.dir).mkdir(parents=True, exist_ok=True)
    return run(args) if args.action == "run" else start(args)


if __name__ == "__main__":
    sys.exit(main())
