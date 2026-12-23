------------------------------ MODULE Handover ------------------------------
(***************************************************************************)
(* Server 进程更替与交接模型：覆盖进程崩溃、卡死、重启及部署期间新旧进程   *)
(* 并存的临界场景。                                                        *)
(*                                                                         *)
(* 任一时刻至多只有一个进程允许打开用户词库（即持有任意 Rime session，     *)
(* 包括为保持词库常驻而预建的 session），卡死、正在退出或执行部署的进程均  *)
(* 计入在内。因此 v1 与 v2 输入管道也必须由同一个 Server 进程统一提供。    *)
(***************************************************************************)
EXTENDS Integers, FiniteSets
CONSTANTS Procs, MaxFault, MaxDeploy, Bugs
VARIABLES
  st,      \* 各进程状态：Server 进程为 "none"/"starting"/"serving"/"draining"/"hung"/"dead"，
           \* 部署进程为 "waiting"/"deploying"
  lock,    \* 用户数据排他锁的持有者（0 表示空闲）；进程退出或被强杀时由操作系统自动释放
  open,    \* 当前打开了用户词库的进程集合
  pipe,    \* 当前正在监听输入 Named Pipe 的进程集合
  want,    \* Broker 当前托管的 Server 进程编号（0 表示需要启动新进程）
  tip,     \* TIP 连接过的最新 Server 进程编号
  faults, deploys
vars == <<st, lock, open, pipe, want, tip, faults, deploys>>

Init == /\ st = [p \in Procs |-> "none"] /\ lock = 0 /\ open = {} /\ pipe = {}
        /\ want = 0 /\ tip = 0 /\ faults = 0 /\ deploys = 0
Alive(p)  == st[p] \notin {"none", "dead"}
Set(p, s) == st' = [st EXCEPT ![p] = s]
Fresh(p)  == st[p] = "none" /\ \A i \in Procs : i < p => st[i] # "none"

Requested == \E p \in Procs : st[p] = "waiting"    \* 是否存在等待执行部署的进程

\* Broker 确认旧进程已全部退出、且当前无部署请求在等待时，才启动新的 Server 进程。
Launch(p) ==
  /\ want = 0 /\ Fresh(p) /\ ~Requested
  /\ "LaunchEarly" \in Bugs \/ \A i \in Procs : ~Alive(i)
  /\ Set(p, "starting") /\ want' = p
  /\ UNCHANGED <<lock, open, pipe, tip, faults, deploys>>

\* 启动顺序：先获取用户数据锁，再打开词库，最后监听管道；若锁尚未释放则一直等待。
\* 实际实现也可以先退出并交由 Broker 重试，二者语义等价。
Serve(p) ==
  /\ st[p] = "starting" /\ lock = 0
  /\ Set(p, "serving") /\ lock' = p /\ open' = open \cup {p} /\ pipe' = pipe \cup {p}
  /\ UNCHANGED <<want, tip, faults, deploys>>

\* 部署进程同样需要打开用户词库，且用户随时可能触发部署。部署进程必须先通知 Broker，
\* 由 Broker 通知正在服务的 Server 主动退出，否则部署进程将永远等不到锁。
StartDeploy(p) ==
  /\ deploys < MaxDeploy /\ deploys' = deploys + 1 /\ Fresh(p) /\ Set(p, "waiting")
  /\ UNCHANGED <<lock, open, pipe, want, tip, faults>>
Deploy(p) ==
  /\ st[p] = "waiting" /\ (lock = 0 \/ "DeployWithoutLock" \in Bugs)
  /\ Set(p, "deploying") /\ open' = open \cup {p}
  /\ lock' = IF lock = 0 THEN p ELSE lock
  /\ UNCHANGED <<pipe, want, tip, faults, deploys>>

Exit(p) ==
  /\ Set(p, "dead") /\ pipe' = pipe \ {p} /\ open' = open \ {p}
  /\ lock' = IF lock = p THEN 0 ELSE lock
  /\ want' = IF want = p THEN 0 ELSE want
  /\ UNCHANGED <<tip, deploys>>

Yield(p)    == st[p] = "serving" /\ Requested /\ "NoYield" \notin Bugs

\* 重启、版本更新或为部署让位：先停止监听管道，再关闭所有 session，最后才释放数据锁。
Drain(p)    == /\ st[p] = "serving" /\ Set(p, "draining") /\ pipe' = pipe \ {p}
               /\ \/ faults < MaxFault /\ faults' = faults + 1
                  \/ Yield(p) /\ UNCHANGED faults
               /\ want' = IF "LaunchEarly" \in Bugs THEN 0 ELSE want
               /\ UNCHANGED <<lock, open, tip, deploys>>
Finish(p)   == st[p] \in {"draining", "deploying"} /\ Exit(p) /\ UNCHANGED faults
CrashP(p)   == faults < MaxFault /\ Alive(p) /\ Exit(p) /\ faults' = faults + 1
\* 卡死的进程依然占用着用户词库和数据锁。
HangP(p)    == /\ faults < MaxFault /\ Alive(p) /\ st[p] # "hung"
               /\ Set(p, "hung") /\ faults' = faults + 1
               /\ UNCHANGED <<lock, open, pipe, want, tip, deploys>>
\* 超过看门狗期限后强制终止卡死进程；数据锁随进程退出由系统释放，绝不允许其他进程强行抢锁。
ForceKill(p) == /\ "NeverForce" \notin Bugs /\ st[p] = "hung" /\ Exit(p)
                /\ UNCHANGED faults
Connect(p)  == p \in pipe /\ tip' = p
               /\ UNCHANGED <<st, lock, open, pipe, want, faults, deploys>>

\* 故障注入动作
Wrong(p) ==
  /\ \/ /\ "ListenBeforeLock" \in Bugs /\ st[p] = "starting"
        /\ pipe' = pipe \cup {p} /\ UNCHANGED <<lock, open>>
     \/ /\ "OpenBeforeLock" \in Bugs /\ st[p] = "starting"
        /\ open' = open \cup {p} /\ UNCHANGED <<lock, pipe>>
     \/ /\ "UnlockBeforeClose" \in Bugs /\ st[p] = "draining" /\ lock = p
        /\ lock' = 0 /\ UNCHANGED <<open, pipe>>
     \/ /\ "StealLock" \in Bugs /\ st[p] = "starting" /\ lock # 0 /\ st[lock] = "hung"
        /\ lock' = 0 /\ UNCHANGED <<open, pipe>>
  /\ UNCHANGED <<st, want, tip, faults, deploys>>

Next == \E p \in Procs :
  \/ Launch(p) \/ Serve(p) \/ StartDeploy(p) \/ Deploy(p) \/ Drain(p) \/ Finish(p)
  \/ CrashP(p) \/ HangP(p) \/ ForceKill(p) \/ Connect(p) \/ Wrong(p)
Spec == /\ Init /\ [][Next]_vars
        /\ \A p \in Procs : /\ WF_vars(Launch(p)) /\ WF_vars(Serve(p)) /\ WF_vars(Deploy(p))
                            /\ WF_vars(Finish(p)) /\ WF_vars(ForceKill(p))
                            /\ WF_vars(Yield(p) /\ Drain(p))

\* 任一时刻至多只有一个进程打开用户词库，且该进程必然持有用户数据锁。
OneOwner     == Cardinality(open) <= 1 /\ \A p \in open : lock = p
\* 任一时刻至多只有一个进程在监听输入管道，且该进程必须已经打开用户词库。
OneListener  == Cardinality(pipe) <= 1 /\ pipe \subseteq open
\* TIP 连接的 Server 进程编号单调递增，不会在新旧进程之间来回震荡。
TipForward   == [][tip' >= tip]_vars
\* 经过有限次故障与部署后，系统最终总会稳定在某个可用的 Server 进程上。
AlwaysServes == <>[](\E p \in Procs : st[p] = "serving")
\* 每次部署请求最终都会结束（正常完成，或因崩溃/强制终止而明确失败）。
DeployEnds   == \A p \in Procs : (st[p] = "waiting") ~> (st[p] = "dead")
NeverWaits   == ~(\E p, h \in Procs : st[p] = "starting" /\ lock = h /\ h # p)
=============================================================================
