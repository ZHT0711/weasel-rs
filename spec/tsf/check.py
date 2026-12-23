#!/usr/bin/env python3
"""使用 TLC 运行 TSF 交互规约的模型检查套件。

  python3 spec/tsf/check.py                       运行全部检查
  python3 spec/tsf/check.py --list                列出所有检查及预期结果
  python3 spec/tsf/check.py --keep callback/      筛选运行并保留配置、日志与反例

正向用例要求全部性质成立；负向用例（reach/ 与 fault/）要求精准命中指定性质或真正的 TLC 死锁。
"""
import argparse
import os
import re
import shutil
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass
from pathlib import Path

HERE = Path(__file__).resolve().parent
IPC = HERE.parent / "ipc-v2"
sys.dont_write_bytecode = True
sys.path.insert(0, str(IPC))
import suite as ipc  # noqa: E402

TEMPORAL = ipc.TEMPORAL | {
    "Spec", "NoExpiredEdit", "WholeGrant", "FinishOwnRange", "NeverTerminated",
    "NeverDestroyedPending", "AsyncFIFO", "RejectedIntact", "NoSpin", "Routing",
    "NoPhantom", "CallbackReturns", "NeverUnwritten", "NeverDeclinedCommit", "NeverRevoked",
    "InlineBatch", "CurrentLayout", "NeverDeferred", "NoEarlyStart", "UseTop", "NeverRevisited", "NeverRestart",
}


@dataclass(frozen=True)
class Case:
    name: str
    module: str
    spec: str
    constants: dict
    checks: tuple
    expected: str = ""


CASES = []


def model(module, spec, **defaults):
    def add(name, *checks, bug=None, expect="", **options):
        constants = dict(defaults, Bugs={bug} if bug else set()) | options
        if expect and expect != "Deadlock":
            checks = (expect,)
        CASES.append(Case(name, module, spec, constants, checks, expect))
    return add


# 状态空间随输入数、上下文数与外部故障组合呈指数增长，因此按场景分别设置边界。
# 1. TsfIpc：编辑会话安全性、活性、缺陷注入与可达性探针
base = ipc.protocol.constants | dict(N=1, Kinds={"P"}, MaxCtx=2, HostFaults=True)
host = model("TsfIpc", "HostSpec", **base)
safety = ["Spec", *ipc.PROTOCOL, "NoExpiredEdit", "WholeGrant", "CountOnce", "FinishOwnRange", "EndOnce",
          "ShownInVisit", "EditBound", "NoNestedWait", "AsyncFIFO", "NoGrantAfterDestroy",
          "RejectedIntact", "NoPhantom", "DeliveryMatches", "NoCommittedPreedit", "InlineBatch"]
host("ipc/edit", *safety, N=2)
host("ipc/select", *safety, N=2, Kinds={"P", "S"}, MaxCtx=1)
host("ipc/replay", *safety, N=2, Kinds={"P", "C"}, MaxCtx=1)
host("ipc/reconnect", *safety, MaxConn=2, MaxCrash=1)
host("ipc/modifier", *safety, N=3, Kinds={"D", "U"}, MaxCtx=1)
live = model("TsfIpc", "Progress", **(base | dict(Kinds={"P", "C"})))
progress = ["HostReleased", "KeysResolve", "OutputDrains", "CallbackReturns"]
live("live/refusal", *progress)
live("live/replay", *progress, N=2, MaxCtx=1)
host("fault/inline", expect="NoCommittedPreedit", bug="KeepCommitted", N=2, MaxCtx=1)
host("fault/delivery", expect="DeliveryMatches", bug="SkipDelivery")
host("fault/fifo", expect="AsyncFIFO", bug="OutOfOrder", N=2)
host("fault/destroy", expect="NoGrantAfterDestroy", bug="GrantDestroyed")
host("fault/refuse", expect="RejectedIntact", bug="CancelPending")
host("fault/composition", expect="NoPhantom", bug="NullComposition")
host("fault/phantom-restart", expect="NoPhantom", bug="PhantomRestart", N=2, MaxCtx=1)
host("fault/expired", expect="NoExpiredEdit", bug="StaleCookie", N=2)
host("ipc/ranges", "FinishOwnRange", "EndOnce", N=2, MaxCtx=3, HostFaults=False)
host("fault/finish-all", expect="FinishOwnRange", bug="ClearAllFinished", N=2, MaxCtx=3, HostFaults=False)
host("fault/retain", expect="FinishOwnRange", bug="RetainFinished")
host("fault/end-twice", expect="EndOnce", bug="EndTwice")
host("fault/finish", expect="FinishOwnRange", bug="EndCurrent", N=2)
host("fault/job", expect="FinishOwnRange", bug="WrongJob")
host("fault/duplicate", expect="CountOnce", bug="DoubleWrite")
host("fault/batch", expect="WholeGrant", bug="ShortBatch", N=2, MaxCtx=1)
host("fault/repeat", expect="WholePress", bug="RepeatRestarts", N=2, Kinds={"D"})
host("reach/stale", expect="NeverStale")
host("reach/late-finish", expect="NeverFinishedLate", N=2)
host("reach/sync-first", expect="NeverOvertaken")
host("reach/refuse", expect="NeverRefused")
host("reach/terminate", expect="NeverTerminated")
host("reach/decline", expect="NeverDeclined")
host("reach/decline-commit", expect="NeverDeclinedCommit")
host("reach/restart", expect="NeverRestart", N=2, MaxCtx=1)
host("reach/unwritten", expect="NeverUnwritten")
host("reach/destroy", expect="NeverDestroyedPending")
host("reach/revoke", expect="NeverRevoked")
host("reach/replay", expect="NeverInjected", N=2, Kinds={"P", "C"}, MaxCtx=1)
host("reach/batch", expect="NeverBatch", N=2, MaxCtx=1)

# 2. TsfCallbacks：同步重入调用栈、本地锁死锁检测与等待预算
stack = model("TsfCallbacks", "Spec", Depth=3, WaitTicks=2)
stack("callback/stack", "OwnerValid", "NoUpgrade", "AsyncOnEndEdit", "WaitUnlocked", "WaitBound", "NoSpin")
stack("fault/sync-notify", expect="AsyncOnEndEdit", bug="SyncOnEnd")
stack("reach/async-notify", expect="NeverAsyncRequest")
stack("fault/lock", expect="Deadlock", bug="BlockingLock")
stack("fault/upgrade", expect="NoUpgrade", bug="Upgrade")
stack("fault/wait", expect="WaitUnlocked", bug="WaitLocked")
stack("fault/budget", expect="WaitBound", bug="RestartWait")
stack("reach/contention", expect="NeverContended")
stack("reach/inline", expect="NeverInline")
stack("reach/notify", expect="NeverNotified")

# 3. TsfKeys：两阶段按键路由与 KeyPair 投影
key = model("TsfKeys", "KeySpec", MaxDown=3)
key("keys/pair", "Spec", "NothingStuck", "NoStrayUp", "Routing", "OneDispatch")
key("fault/key-twice", expect="OneDispatch", bug="DispatchTwice")
key("fault/key-verdict", expect="Routing", bug="ForwardEaten")
key("fault/key-up", expect="NothingStuck", bug="FollowLastDown")
key("reach/repeat", expect="NeverRepeat")
key("reach/confirm", expect="NeverConfirmed")
key("reach/forward", expect="NeverPassed")

# 4. TsfLayout：锚点矩形取样、DPI 转换与发布新鲜度
layout = model("TsfLayout", "LayoutSpec", MaxChanges=1, **base)
layout("layout/change", "Spec", "CurrentAnchor", "BothCorners", "SendFresh", MaxChanges=2)
layout("layout/update", "Spec", "CurrentAnchor", "BothCorners", "SendFresh", N=2, MaxCtx=1)
layout("fault/screen", expect="CurrentAnchor", bug="StaleView")
layout("fault/cancel", expect="CurrentAnchor", bug="AfterCancel", N=2, MaxCtx=1)
layout("fault/drop", expect="SendFresh", bug="DropAnchor")
layout("fault/anchor", expect="CurrentAnchor", bug="StaleAnchor")
layout("fault/dpi", expect="BothCorners", bug="HalfScaled")
layout("reach/scroll", expect="NeverScrolled")
layout("reach/round-trip", expect="NeverReturned", MaxChanges=2)
layout("reach/left", expect="NeverOnLeft")
layout("reach/supersede", expect="NeverSuperseded", N=2, MaxCtx=1)

# 5. TsfLifetime：激活、停用资源释放与 context 栈
life = model("TsfLifetime", "Spec")
life("lifetime/service", "Released", "NoRevokedGrant", "TopOnly", "ResourcesClosed", "NoEarlyStart", "UseTop")
life("fault/pop-grant", expect="UseTop", bug="StaleTop")
life("reach/pop-grant", expect="NeverRevisited")
life("fault/restart", expect="NoEarlyStart", bug="RestartEarly")
life("fault/manager", expect="Released", bug="KeepManager")
life("fault/rollback", expect="ResourcesClosed", bug="LeakSink")
life("fault/reactivate", expect="NoRevokedGrant", bug="GrantRevoked")
life("fault/pop", expect="TopOnly", bug="KeepTop")
life("reach/deferred", expect="NeverDeferred")
life("reach/resume", expect="NeverResumed")

# 6. TsfUi：UILess 候选列表生命周期与异步布局发布
ui = model("TsfUi", "Spec")
ui("ui/list", "Paired", "Controlled", "HiddenUpdated", "CurrentLayout")
ui("fault/hide", expect="Controlled", bug="IgnoreHide")
ui("fault/update-ui", expect="HiddenUpdated", bug="SkipUpdate")
ui("fault/miss-change", expect="HiddenUpdated", bug="MissChange")
ui("fault/end-ui", expect="Paired", bug="SkipEnd")
ui("fault/old-ui", expect="CurrentLayout", bug="OldUI")
ui("reach/hidden", expect="NeverHidden")
ui("reach/reused", expect="NeverReused")


def value(x):
    if isinstance(x, set):
        return "{" + ", ".join(value(v) for v in sorted(x)) + "}"
    if isinstance(x, str):
        return f'"{x}"'
    return str(x).upper()


def config(case):
    lines = [f"SPECIFICATION {case.spec}"]
    # 其余模块在有限输入耗尽后允许正常停机；回调栈随时可接收新调用，必须保留 TLC 死锁检测。
    if case.module != "TsfCallbacks":
        lines.append("CHECK_DEADLOCK FALSE")
    lines += [f"CONSTANT {k} = {value(v)}" for k, v in case.constants.items()]
    for prop in case.checks:
        kind = "PROPERTY" if prop in TEMPORAL else "INVARIANT"
        lines.append(f"{kind} {prop}")
    return "\n".join(lines) + "\n"


def run(case, root, jar, timeout):
    folder = root / case.name.replace("/", ".")
    folder.mkdir()
    # 为每个 TLC 进程提供独立工作目录与临时目录，避免并发解压标准模块或写反例文件时冲突并污染源码目录。
    for path in [*HERE.glob("[!.]*.tla"), *(IPC / f"{m}.tla" for m in ("WeaselIpc", "InputMethod", "KeyPair"))]:
        shutil.copyfile(path, folder / path.name)
    (folder / "test.cfg").write_text(config(case), encoding="utf-8")
    cmd = ["java", "-Xmx1g", "-XX:+UseSerialGC", f"-Djava.io.tmpdir={folder}", "-cp", jar,
           "tlc2.TLC", "-workers", "1", "-config", "test.cfg", case.module + ".tla"]
    log = folder / "tlc.log"
    with log.open("w") as stream:
        try:
            code = subprocess.run(cmd, cwd=folder, stdout=stream, stderr=subprocess.STDOUT,
                                  timeout=timeout).returncode
        except subprocess.TimeoutExpired:
            return False, "超时"
    output = log.read_text(encoding="utf-8", errors="replace")
    states = re.findall(r"([\d,]+) distinct states found", output)
    if case.expected == "Deadlock":
        ok = code == 11 and "Error: Deadlock reached." in output
    elif case.expected:
        ok = code in (12, 13) and re.search(
            rf"Error: (?:Invariant|Action property) {case.expected} is violated", output)
    else:
        ok = code == 0 and "Model checking completed" in output
    detail = f"{states[-1] if states else '?'} states"
    if not ok:
        detail += f"  exit={code}  {log}"
    return bool(ok), detail


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("names", nargs="*", help="按名称子串筛选检查项")
    parser.add_argument("--list", action="store_true", help="仅列出匹配的检查及预期结果，不实际运行")
    parser.add_argument("--keep", action="store_true", help="保留临时目录中的配置、日志与反例")
    parser.add_argument("--jobs", type=int, default=2, help="并发运行的检查任务数（默认 2）")
    parser.add_argument("--timeout", type=int, default=240, help="单项检查的超时时间，单位为秒（默认 240）")
    args = parser.parse_args()
    cases = [c for c in CASES if not args.names or any(s in c.name for s in args.names)]
    if not cases or min(args.timeout, args.jobs) < 1:
        parser.error("检查项、并发数和超时必须为正")
    if args.list:
        for c in cases:
            print(c.name, c.expected and f"反例 {c.expected}" or "成立")
        return
    jar = Path(os.environ.get("TLA2TOOLS", "/usr/local/lib/tla2tools.jar")).resolve()
    if not jar.is_file() or not shutil.which("java"):
        parser.error("需要 java 和 TLA2TOOLS 指向的 tla2tools.jar")
    root = Path(tempfile.mkdtemp(prefix="tsf-tlc-"))
    print(root, flush=True)
    failed = 0
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        tasks = {pool.submit(run, c, root, jar, args.timeout): c for c in cases}
        for task in as_completed(tasks):
            c = tasks[task]
            ok, detail = task.result()
            failed += not ok
            expected = f"反例 {c.expected}" if c.expected else "成立"
            print(f"{'OK' if ok else 'FAIL'} {c.name:<24} {expected:<24} {detail}", flush=True)
    if failed:
        sys.exit(f"{failed}/{len(cases)} 项不符合预期")
    print(f"{len(cases)} 项全部符合预期")
    if not args.keep:
        shutil.rmtree(root)


if __name__ == "__main__":
    main()
