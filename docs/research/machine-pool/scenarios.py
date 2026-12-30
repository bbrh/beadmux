#!/usr/bin/env python3
"""Fault and race scenarios of pool.py. All commands only sleep, and the
headroom is a file, thus the scenarios put no load on the machine. The
scenarios run at the same time, each with its own pool directory."""
import json, os, signal, subprocess, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

POOL = str(Path(__file__).with_name("pool.py"))


class World:
    def __init__(self, room=8000):
        self.dir = Path(tempfile.mkdtemp(prefix="pool-"))
        self.room = self.dir / "room"
        self.set_room(room)
        self.log = self.dir / "log"

    def set_room(self, mib):
        new = self.room.with_suffix(".new")
        new.write_text(str(mib))
        new.replace(self.room)

    def pool(self, action, *options, sh, cwd=None):
        env = dict(os.environ, POOL_FAKE_HEADROOM=str(self.room), LOG=str(self.log))
        return subprocess.Popen(
            [sys.executable, POOL, "--dir", str(self.dir / "pool"), action,
             "--poll", "0.05", *options, "--", "sh", "-c", sh],
            env=env, cwd=cwd, stderr=subprocess.PIPE, text=True)

    def lines(self):
        return self.log.read_text().splitlines() if self.log.exists() else []

    def wait_line(self, text):
        end = time.monotonic() + 10
        while text not in self.lines():
            assert time.monotonic() < end, f"no line {text}"
            time.sleep(0.02)


JOB = 'echo "+" >>"$LOG"; sleep 0.3; echo "-" >>"$LOG"'


def overlap(lines):
    now = most = 0
    for line in lines:
        now += 1 if line == "+" else -1
        most = max(most, now)
    return most


def projects_share_one_slot():
    w = World()
    dirs = [tempfile.mkdtemp(prefix=f"project-{n}-") for n in range(4)]
    jobs = [w.pool("run", sh=JOB, cwd=dirs[n % 4]) for n in range(8)]
    codes = [j.wait() for j in jobs]
    assert codes == [0] * 8 and overlap(w.lines()) == 1, (codes, w.lines())
    return "8 jobs from 4 directories: at most 1 at a time"


def without_the_pool_they_overlap():
    w = World()
    jobs = [subprocess.Popen(["sh", "-c", JOB], env=dict(os.environ, LOG=str(w.log)))
            for _ in range(8)]
    [j.wait() for j in jobs]
    most = overlap(w.lines())
    assert most > 1
    return f"8 direct jobs that bypass the pool: {most} at a time"


def killed_owner_and_child_free_the_slot():
    w = World()
    owner = w.pool("run", sh='echo $$ >>"$LOG"; exec sleep 30')
    while not w.lines():
        time.sleep(0.02)
    child = int(w.lines()[0])
    owner.kill(); owner.wait()
    second = w.pool("run", "--wait", "0.5", sh="true")
    held = second.wait()
    os.kill(child, signal.SIGKILL)
    begin = time.monotonic()
    third = w.pool("run", "--wait", "5", sh="true").wait()
    assert (held, third) == (75, 0), (held, third)
    return ("SIGKILL of the wrapper only: slot stays with the live command. "
            f"After its end: free in {time.monotonic() - begin:.2f} s")


def cancel_stops_the_group():
    w = World()
    owner = w.pool("run", sh='sleep 30 & echo $! >>"$LOG"; wait')
    while not w.lines():
        time.sleep(0.02)
    grandchild = int(w.lines()[0])
    owner.send_signal(signal.SIGTERM); owner.wait()
    time.sleep(0.2)
    stat = Path(f"/proc/{grandchild}/stat")
    alive = stat.exists() and stat.read_text().rsplit(")", 1)[1].split()[0] != "Z"
    assert not alive and w.pool("run", "--wait", "1", sh="true").wait() == 0
    return "SIGTERM of the wrapper: the group ends and the slot is free"


def escaped_daemon_keeps_the_slot():
    w = World()
    owner = w.pool("run", sh='setsid sleep 3 & sleep 0.2')
    owner.wait()
    held = w.pool("run", "--wait", "0.5", sh="true").wait()
    free = w.pool("run", "--wait", "6", sh="true").wait()
    assert (held, free) == (75, 0), (held, free)
    return "a daemon that leaves the group keeps the slot until it ends"


def queued_job_wakes_under_low_memory():
    w = World()
    first = w.pool("run", sh='echo one >>"$LOG"; sleep 0.6')
    w.wait_line("one")
    second = w.pool("run", "--wait", "8", sh='echo two >>"$LOG"')
    w.set_room(1500)
    first.wait(); time.sleep(0.6)
    early = "two" in w.lines()
    w.set_room(8000)
    begin = time.monotonic()
    code = second.wait()
    text = second.stderr.read()
    assert not early and code == 0 and "headroom 1500" in text, text
    return f"no run at 1500 MiB, run {time.monotonic() - begin:.2f} s after the recovery"


def pressure_that_stays_gives_exit_75():
    w = World(500)
    job = w.pool("run", "--wait", "0.5", sh='echo ran >>"$LOG"')
    assert job.wait() == 75 and not w.lines()
    return "exit 75 after the time limit, the command did not run"


def light_work_continues():
    w = World()
    heavy = w.pool("run", sh='echo one >>"$LOG"; sleep 1')
    w.wait_line("one")
    begin = time.monotonic()
    subprocess.run(["git", "--version"], stdout=subprocess.DEVNULL, check=True)
    took = time.monotonic() - begin
    assert heavy.poll() is None
    heavy.wait()
    return f"a command without the pool ran in {took * 1000:.0f} ms while the slot was in use"


def starts_race_for_the_last_capacity():
    # Space for two starts of 512 above a reserve of 1024.
    w = World(2100)
    jobs = [w.pool("start", "--settle", "1.5", sh='echo claim >>"$LOG"') for _ in range(8)]
    codes = sorted(j.wait() for j in jobs)
    assert codes == [0, 0] + [75] * 6 and len(w.lines()) == 2, (codes, w.lines())
    return "8 starts at the same time, space for 2: 2 claims, 6 held without a claim"


def crashed_start_leaves_no_reservation():
    w = World(1600)
    first = w.pool("start", sh='echo one >>"$LOG"; sleep 1')
    w.wait_line("one")
    during = w.pool("start", sh="true").wait()
    first.kill(); first.wait()
    after = w.pool("start", sh="true").wait()
    left = [p.name for p in (w.dir / "pool").glob("start-*")]
    assert (during, after, left) == (75, 0, []), (during, after, left)
    return "SIGKILL of a start: the next start gets the capacity at once"


def no_double_count():
    w = World(2100)
    first = w.pool("start", "--settle", "0", sh="true").wait()
    w.set_room(1600)  # The agent now uses 500 MiB, and its reservation ended.
    second = w.pool("start", sh="true").wait()
    assert (first, second) == (0, 0)
    return "a started agent counts only in the headroom"


def nested_call_does_not_block():
    w = World()
    code = w.pool("run", "--wait", "1", sh=f'"{sys.executable}" "{POOL}" --dir '
                  f'"{w.dir}/pool" run --wait 1 -- sh -c \'echo in >>"$LOG"\'').wait()
    assert code == 0 and w.lines() == ["in"], (code, w.lines())
    return "a pool command inside a pool command uses the same slot"


SCENARIOS = [nested_call_does_not_block, projects_share_one_slot, without_the_pool_they_overlap,
             killed_owner_and_child_free_the_slot, cancel_stops_the_group,
             escaped_daemon_keeps_the_slot, queued_job_wakes_under_low_memory,
             pressure_that_stays_gives_exit_75, light_work_continues,
             starts_race_for_the_last_capacity, crashed_start_leaves_no_reservation,
             no_double_count]


def attempt(scenario):
    try:
        return scenario.__name__, True, scenario()
    except Exception as error:  # A scenario reports, and the others continue.
        return scenario.__name__, False, repr(error)


with ThreadPoolExecutor(len(SCENARIOS)) as threads:
    results = list(threads.map(attempt, SCENARIOS))
for name, passed, text in results:
    print("PASS" if passed else "FAIL", name, "-", text)
sys.exit(not all(passed for _, passed, _ in results))
