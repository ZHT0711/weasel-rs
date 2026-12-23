#!/usr/bin/env python3
"""使用 TLC 运行 suite.py 中定义的模型检查。

  ./check.py                  运行全部检查
  ./check.py timed engine     只运行名称包含指定关键字的检查
  ./check.py --list           列出所有检查及其说明
"""

import argparse
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass
from pathlib import Path

sys.dont_write_bytecode = True   # 避免在源码目录生成 __pycache__

import suite  # noqa: E402

HERE = Path(__file__).resolve().parent
DEFAULT_JAR = "/usr/local/lib/tla2tools.jar"

# TLC 进程退出码
TLC_OK = 0
TLC_VIOLATED = {12, 13}   # 违反安全性（12）或活性（13）


@dataclass
class Result:
    check: suite.Check
    passed: bool
    outcome: str
    states: str
    seconds: float
    log: Path


def tla(value):
    """将 Python 值转换为 TLA+ 字面量表示。"""
    match value:
        case bool():
            return "TRUE" if value else "FALSE"
        case str():
            return f'"{value}"'
        case set():
            return "{" + ", ".join(tla(item) for item in sorted(value)) + "}"
        case _:
            return str(value)


def config(check):
    lines = [f"SPECIFICATION {check.spec}", "CHECK_DEADLOCK FALSE"]
    lines += [f"CONSTANT {name} = {tla(value)}" for name, value in check.constants.items()]
    for name in check.properties:
        kind = "PROPERTY" if name in suite.TEMPORAL else "INVARIANT"
        lines.append(f"{kind} {name}")
    return "\n".join(lines) + "\n"


def run(check, workdir, jar, timeout):
    folder = workdir / check.name.replace("/", ".")
    folder.mkdir()
    cfg, log = folder / "check.cfg", folder / "tlc.log"
    cfg.write_text(config(check))
    command = [
        "java", "-XX:+UseSerialGC", "-Xmx1500m",
        # TLC 会将标准模块解压到临时目录，并发执行时各任务必须使用独立目录
        f"-Djava.io.tmpdir={folder}",
        "-cp", jar, "tlc2.TLC",
        "-workers", "1", "-metadir", str(folder / "states"),
        "-config", str(cfg), f"{check.module}.tla",
    ]
    started = time.monotonic()
    with log.open("w") as output:
        try:
            code = subprocess.run(command, cwd=HERE, stdout=output,
                                  stderr=subprocess.STDOUT, timeout=timeout).returncode
        except subprocess.TimeoutExpired:
            code = None

    # 预期失败的检查只配置了单条性质，因此被违反的必然是该性质。
    if code == TLC_OK:
        outcome, passed = "成立", check.must_hold
    elif code in TLC_VIOLATED:
        outcome, passed = "被违反", not check.must_hold
    else:
        outcome, passed = "超时" if code is None else f"TLC 出错（{code}）", False

    counts = re.findall(r"([\d,]+) distinct states", log.read_text())
    return Result(check, passed, outcome, counts[-1] if counts else "-",
                  time.monotonic() - started, log)


def report(result):
    check = result.check
    mark = "✓" if result.passed else "✗"
    print(f"{mark} {check.name:<32}{result.seconds:4.0f}s {result.states:>10} 个状态  {check.about}",
          flush=True)
    if not result.passed:
        expected = "成立" if check.must_hold else "被违反"
        print(f"    {'、'.join(check.properties)}：应当{expected}，实际{result.outcome}")
        print(f"    日志：{result.log}", flush=True)


def main():
    parser = argparse.ArgumentParser(description="使用 TLC 验证 v2 输入协议规约")
    parser.add_argument("names", nargs="*", help="仅运行名称包含指定关键字的检查")
    parser.add_argument("--list", action="store_true", help="仅列出匹配的检查，不实际运行")
    parser.add_argument("--jobs", type=int, default=2, help="并发运行的检查任务数（默认 2）")
    parser.add_argument("--timeout", type=int, default=300, help="单项检查的超时时间，单位为秒（默认 300）")
    args = parser.parse_args()

    checks = [check for check in suite.ALL
              if not args.names or any(name in check.name for name in args.names)]
    if not checks:
        sys.exit("没有匹配的检查")
    if args.list:
        for check in checks:
            print(f"{check.name:<32}{check.about}")
        return

    os.nice(19)   # 降低进程优先级避免与前台程序争抢 CPU，子进程 TLC 会继承该设置
    jar = os.environ.get("TLA2TOOLS", DEFAULT_JAR)
    workdir = Path(tempfile.mkdtemp(prefix="ipc-v2-"))
    with ThreadPoolExecutor(args.jobs) as pool:
        running = [pool.submit(run, check, workdir, jar, args.timeout) for check in checks]
        results = []
        for future in as_completed(running):
            results.append(future.result())
            report(results[-1])

    failed = sum(not result.passed for result in results)
    if failed:
        sys.exit(f"\n{len(results)} 项中有 {failed} 项不符合预期")
    shutil.rmtree(workdir)
    print(f"\n{len(results)} 项全部符合预期")


if __name__ == "__main__":
    main()
