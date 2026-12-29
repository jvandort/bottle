#!/usr/bin/env python3
"""`bottle-vm boot` for tests, out of a VM: the agent in PID, mount and UTS namespaces of its own, on
loop devices, its socket linked to where boot's would be. A disk named host.ext4 is this machine's own
root, as is the bottom of every machine started with $BOTTLE_TEST_HOST_UNDER set, so it has a shell. $BOTTLE_TEST_AGENT is the agent. For $BOTTLE_BOOT, of bottle-vm's tests and bottle-image's.
"""
import ctypes, json, os, signal, subprocess, sys, time
args = sys.argv[1:]
positional, opts, env, mounts, mounted, run = [], {}, [], [], [], None
i = 0
while i < len(args):
    a = args[i]
    if a in ("--cpus", "--mem", "--size", "--hostname", "--console", "--network", "--ca"):
        opts[a] = args[i + 1]; i += 2
    elif a == "--env":
        k, v = args[i + 1].split("=", 1); env.append([k, v]); i += 2
    elif a == "--run":
        run = json.loads(args[i + 1]); i += 2
    elif a == "--mount":
        s, t = args[i + 1].rsplit(":", 1); mounts.append({"source": s, "target": t}); i += 2
    elif a == "--mounted":
        s, t = args[i + 1].rsplit(":", 1); mounted.append((s, t)); i += 2
    elif a == "--nested":
        opts[a] = True; i += 1
    elif a == "--net-direct":
        i += 1
    else:
        positional.append(a); i += 1
sock, upper, disks = positional[0], positional[1], positional[2:]
here = os.path.dirname(opts.get("--console") or upper)  # the machine's directory
config = os.path.join(here, "stand-in.json")
json.dump(opts, open(os.path.join(here, "boot-options.json"), "w"))
loops = []
def attach(path, *flags):
    # Another test's may take the free one it found first.
    for tries in range(50):
        out = subprocess.run(["losetup", "-f", "--show", *flags, path], text=True, capture_output=True)
        if out.returncode == 0:
            loops.append(out.stdout.strip()); return loops[-1]
        time.sleep(0.02)
    for dev in loops:
        subprocess.call(["losetup", "-d", dev])
    sys.exit(out.stderr)
init = ["init"]
if os.environ.get("BOTTLE_TEST_HOST_UNDER") and not any(os.path.basename(d) == "host.ext4" for d in disks):
    init += ["--lower", "/"]
for d in disks:
    init += ["--lower", "/" if os.path.basename(d) == "host.ext4" else attach(d, "-r")]
init += ["--upper", attach(upper), "--config", config, "--unix", "/run/agent.sock"]
mounted = [{"source": attach(s), "target": t} for s, t in mounted]
json.dump({"env": env, "mounts": mounts, "run": run, "mounted": mounted}, open(config, "w"))
if "--hostname" in opts:
    init += ["--hostname", opts["--hostname"]]
# Killed, as a VM is, all of it goes.
dies_with_this = lambda: ctypes.CDLL(None).prctl(1, signal.SIGKILL)  # PR_SET_PDEATHSIG
unshare = subprocess.Popen(["unshare", "-p", "-f", "-m", "-u", "--propagation", "private",
                            "--kill-child", os.environ["BOTTLE_TEST_AGENT"], *init],
                           preexec_fn=dies_with_this)
for _ in range(500):
    kids = open(f"/proc/{unshare.pid}/task/{unshare.pid}/children").read().split()
    if kids and os.path.exists(f"/proc/{kids[0]}/root/run/agent.sock"):
        os.symlink(f"/proc/{kids[0]}/root/run/agent.sock", sock)
        break
    time.sleep(0.02)
# Mounted by now: each is detached once it isn't, however this ends.
for dev in loops:
    subprocess.call(["losetup", "-d", dev])
sys.exit(unshare.wait())
