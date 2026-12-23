---------------------------- MODULE SharedEngine ----------------------------
(***************************************************************************)
(* 多 TIP 共享单引擎线程的公平调度模型，以及检测引擎卡死的看门狗机制。     *)
(*                                                                         *)
(* 本模块为 WeaselIpcTimed 提供前置延迟保证：引擎健康时，任意 TIP 队首的   *)
(* 消息最迟在 SrvLat = |Tips| * OpT 内处理完毕，不受其他 TIP 请求量影响。  *)
(* 同一 TIP 的消息按 FIFO 依次执行，排在第 i 位的消息等待上限为 i * SrvLat。*)
(***************************************************************************)
EXTENDS Integers, FiniteSets
CONSTANTS
  Tips,      \* TIP 编号集合（1..n）
  Cap,       \* 单个 TIP 的最大排队容量（对应协议层的 Window + 2）
  OpT,       \* 正常情况下单次引擎操作的最长耗时（含创建 session）
  WatchT,    \* 单次操作超过该时间即被看门狗判定为卡死
  MaxHang,
  Bugs
Hang == 999
VARIABLES
  q,
  wait,      \* 每个 TIP 当前队首消息已经等待的时间
  cur, age, len, turn, beat, hangs, falseKill
vars == <<q, wait, cur, age, len, turn, beat, hangs, falseKill>>

n == Cardinality(Tips)
Next1(t) == (t % n) + 1
RECURSIVE Pick(_, _)
Pick(t, left) == IF left = 0 THEN 0 ELSE IF q[t] > 0 THEN t ELSE Pick(Next1(t), left - 1)

Init == /\ q = [t \in Tips |-> 0] /\ wait = [t \in Tips |-> 0]
        /\ cur = 0 /\ age = 0 /\ len = 0 /\ turn = 1 /\ beat = 0
        /\ hangs = 0 /\ falseKill = FALSE

Arrive(t) == /\ q[t] < Cap /\ q' = [q EXCEPT ![t] = @ + 1]
             /\ UNCHANGED <<wait, cur, age, len, turn, beat, hangs, falseKill>>

\* 按 TIP 轮转调度（每次从轮到的 TIP 取一条消息），而非全局按到达顺序排队。
Start ==
  /\ cur = 0 /\ \E t \in Tips : q[t] > 0
  /\ cur' \in IF "GlobalQueue" \in Bugs THEN {t \in Tips : q[t] > 0} ELSE {Pick(turn, n)}
  /\ turn' = Next1(cur') /\ age' = 0
  /\ \/ len' \in 1..OpT /\ UNCHANGED hangs
     \/ hangs < MaxHang /\ len' = Hang /\ hangs' = hangs + 1
  /\ UNCHANGED <<q, wait, beat, falseKill>>

Finish ==
  /\ cur # 0 /\ age = len /\ cur' = 0
  /\ q' = [q EXCEPT ![cur] = @ - 1] /\ wait' = [wait EXCEPT ![cur] = 0]
  /\ age' = 0 /\ len' = 0
  \* 看门狗监测的是“当前正在执行的操作已耗时多久”；若改用进队列的心跳，只要任务持续不断，心跳就会被堵死导致误杀
  /\ beat' = IF "QueuedHeartbeat" \in Bugs /\ \E t \in Tips : q'[t] > 0 THEN beat ELSE 0
  /\ UNCHANGED <<turn, hangs, falseKill>>

Kill ==
  /\ "NoKill" \notin Bugs /\ cur # 0 /\ beat >= WatchT
  /\ falseKill' = (falseKill \/ len # Hang)
  /\ q' = [t \in Tips |-> 0] /\ wait' = [t \in Tips |-> 0]
  /\ cur' = 0 /\ age' = 0 /\ len' = 0 /\ beat' = 0
  /\ UNCHANGED <<turn, hangs>>

CanStart == cur = 0 /\ \E t \in Tips : q[t] > 0
Tick ==
  /\ ~CanStart /\ ~(cur # 0 /\ (age = len \/ beat >= WatchT))
  /\ age' = IF cur # 0 THEN age + 1 ELSE 0
  /\ beat' = IF cur # 0 THEN beat + 1 ELSE 0
  /\ wait' = [t \in Tips |-> IF q[t] > 0 THEN wait[t] + 1 ELSE 0]
  /\ UNCHANGED <<q, cur, len, turn, hangs, falseKill>>

Next == Start \/ Finish \/ Kill \/ Tick \/ \E t \in Tips : Arrive(t)
Spec == /\ Init /\ [][Next]_vars
        /\ WF_vars(Start) /\ WF_vars(Finish) /\ WF_vars(Kill) /\ WF_vars(Tick)

\* 队首消息的等待时间不受其他 TIP 负载影响；仅当当前正在执行的操作卡死时，才会叠加看门狗超时 WatchT。
\* 历史上发生过卡死不能放宽后续正常操作的期限。
HeadLatencyBounded == \A t \in Tips : wait[t] <= n * OpT + (IF len = Hang THEN WatchT ELSE 0)
\* 耗时较长但仍在正常范围内的操作不会被看门狗误杀，避免陷入“重启→变慢→再次误杀”的死循环。
NoFalseKill == ~falseKill
\* 引擎卡死必定在 WatchT 内被发现，且看门狗一定会介入终止：任何已开始的任务最终都会结束。
HangDetected == len = Hang => age <= WatchT
WorkEnds == (cur # 0) ~> (cur = 0)
=============================================================================
