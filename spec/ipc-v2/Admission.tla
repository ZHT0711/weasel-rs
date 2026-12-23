----------------------------- MODULE Admission -----------------------------
(***************************************************************************)
(* 连接接入与槽位回收模型：当并发连接数达到上限时，回收已失焦且闲置的      *)
(* TIP 连接以腾出槽位，确保正在输入的用户能够顺利接入。                    *)
(*                                                                         *)
(* SharedEngine 从消息进入引擎队列开始计时，本模块则覆盖之前的连接接入阶段：*)
(*   - 接入：新连接先占用有界的握手槽位，收到合法 Attach 后才进入等待队列；*)
(*     若在期限内仍无可用连接槽位则明确拒绝，交由 TIP 稍后重试；           *)
(*   - 回收：仅挑选已知失去焦点、没有 composition 且无未完成任务的连接。   *)
(*     由于选定与实际撤销之间可能又有新消息到达，撤销前必须在锁内重新核对；*)
(*   - 接管：同一 TIP 的新连接发来 Attach 时，旧连接无论状态如何都必须让出 *)
(*     槽位。Attach 携带 TIP 生成的唯一随机标识，因此即使之前 Attached 丢失*)
(*     导致 TIP 尚不知晓 session ID，Server 也能识别同一 TIP；同时还要处理 *)
(*     旧连接的 Attach 反而晚于新连接到达的乱序场景；                      *)
(*   - 清理：被撤销的连接在底层彻底关闭前仍占用槽位。其断线清理通知可能    *)
(*     延迟送达引擎线程，但仅对当前仍由该连接持有的 session 生效。         *)
(* 具体输入协议与会话数据不在本模块范围内，见 WeaselIpc。                  *)
(***************************************************************************)
EXTENDS Integers, FiniteSets

CONSTANTS
  Tips,        \* TIP 集合，每个 TIP 对应一个独立 session
  Cap,         \* 正式连接槽位上限
  PendingCap,  \* 握手中及等待正式槽位的连接数上限
  SessionCap,  \* 并发 session 数量上限
  HandshakeT,  \* 等待客户端发送 Attach 的超时上限
  AdmitT,      \* 收到 Attach 后，等待正式连接槽位的超时上限
  KnockT,      \* 连上 Named Pipe 但 Server 迟迟未 accept 时，TIP 主动放弃的超时上限
  CloseT,      \* 连接被撤销后，完成底层关闭并归还槽位的最长时间
  Mute,        \* 模拟异常行为：连上管道后从不发送 Attach 的 TIP 集合
  Hold,        \* 模拟异常行为：失去焦点后不向 Server 上报、导致无法被回收的 TIP 集合
  MaxAbandon,  \* TIP 主动放弃连接但 Server 未立即感知的次数上限
  Notices,     \* Server 最终是否能感知到上述 TIP 异常离开的情况
  LastStep,    \* 单项引擎任务拆分的步骤数（排队、执行、回包）；做时序/活性检查时可合并为 1
  Bugs

\* 每个 TIP 的连接交替使用 0/1 两个编号，区分当前新连接与尚未清理完毕的旧连接。
Conns == Tips \X {0, 1}
Nobody == 2

VARIABLES
  focus,      \* 当前拥有焦点的 TIP
  typing,     \* 焦点 TIP 当前是否处于 composition 中
  tip, cur,   \* TIP 状态（"down"/"trying"/"up"）及其最近发起的连接编号
  \* Server 侧感知的连接状态
  st,         \* "gone" 已关闭；"knock" 占用预建的 Named Pipe 实例；"pipe" 已 accept 等待 Attach；
              \* "wait" 已收 Attach 等待正式槽位；"open" 正常服务中；"closing" 已撤销待关闭；
              \* "dropping" 未获准接入即直接关闭（仍占用握手槽位）
  age,        \* 连接在当前阶段已停留的时间
  seen,       \* Server 已知的焦点状态："?" 尚未上报，"yes" 有焦点，"no" 已失焦
  comp,       \* Server 已知该连接是否处于 composition 中
  work,       \* 未完成任务的当前步骤（0 表示空闲）；执行期间若有新任务到达不再细分
  victim,     \* 已选定待回收的连接（单元素集合，无目标时为空集）
  unclean,    \* 已关闭但引擎线程尚未处理其断线通知的连接集合
  knows,      \* TIP 是否曾收到过 Attached（从而知晓自己的 session ID）
  own,        \* 各 TIP 的 session 当前由哪个编号的连接持有；Nobody 表示已断线，-1 表示无 session
  abandons

conn == <<st, age, seen, comp, work>>
vars == <<focus, typing, tip, cur, conn, victim, unclean, knows, own, abandons>>

InState(S) == {c \in Conns : st[c] \in S}
Used     == Cardinality(InState({"open", "closing"} \cup IF "DropTakesSlot" \in Bugs THEN {"dropping"} ELSE {}))
Pending  == Cardinality(InState({"pipe", "wait"} \cup IF "DropTakesSlot" \in Bugs THEN {} ELSE {"dropping"}))
Sessions == {t \in Tips : own[t] # -1}
Mine(t)  == <<t, cur[t]>>
Other(c) == <<c[1], 1 - c[2]>>

Idle(c) == st[c] = "open" /\ seen[c] = "no" /\ ~comp[c] /\ work[c] = 0
\* 同一 TIP 已有更新的连接（连接按建立顺序切换，cur 始终指向最新的连接）。
Outdated(c)   == c # Mine(c[1])
\* 若采用缺陷规则 KnownBySession，则仅在 TIP 获知 session ID 后 Server 才能识别同一 TIP
Known(c)      == "KnownBySession" \in Bugs => knows[c[1]]
Superseded(c) == /\ st[c] = "open" /\ Outdated(c) /\ st[Other(c)] = "wait"
                 /\ "NoSupersede" \notin Bugs /\ Known(c)
Late(c)       == st[c] = "wait" /\ Outdated(c) /\ st[Other(c)] = "open"

Init ==
  /\ focus \in Tips /\ typing = FALSE /\ tip = [t \in Tips |-> "down"] /\ cur = [t \in Tips |-> 0]
  /\ st = [c \in Conns |-> "gone"] /\ age = [c \in Conns |-> 0]
  /\ seen = [c \in Conns |-> "?"] /\ comp = [c \in Conns |-> FALSE]
  /\ work = [c \in Conns |-> 0]
  /\ victim = {} /\ unclean = {} /\ own = [t \in Tips |-> -1] /\ abandons = 0
  /\ knows = [t \in Tips |-> FALSE]

Enter(c, s) == st' = [st EXCEPT ![c] = s] /\ age' = [age EXCEPT ![c] = 0]
Fresh(c) == /\ seen' = [seen EXCEPT ![c] = "?"] /\ comp' = [comp EXCEPT ![c] = FALSE]
            /\ work' = [work EXCEPT ![c] = 0]
KeepConn == UNCHANGED <<seen, comp, work>>

----------------------------------------------------------------------------
\* 用户与 TIP 行为

\* 失去焦点时必定取消当前 composition。
MoveFocus ==
  /\ focus' \in Tips \ {focus} /\ typing' = FALSE
  /\ UNCHANGED <<knows, tip, cur, conn, victim, unclean, own, abandons>>

\* 仅在获得焦点时发起连接。即使 Server 暂未调用 accept，客户端也可能连上系统预建的 Named Pipe 实例。
Connect(t) ==
  /\ focus = t /\ tip[t] = "down"
  /\ \E g \in {0, 1} :
       LET c == <<t, g>> IN
       /\ st[c] = "gone" /\ c \notin unclean
       /\ InState({"knock"}) = {}
       /\ cur' = [cur EXCEPT ![t] = g] /\ tip' = [tip EXCEPT ![t] = "trying"]
       /\ Enter(c, "knock") /\ Fresh(c)
  /\ UNCHANGED <<knows, focus, typing, victim, unclean, own, abandons>>

SendAttach(t) ==
  /\ t \notin Mute /\ tip[t] = "trying" /\ st[Mine(t)] = "pipe" /\ Enter(Mine(t), "wait")
  /\ KeepConn /\ UNCHANGED <<knows, focus, typing, tip, cur, victim, unclean, own, abandons>>

\* TIP 已放弃的旧连接，其 Attach 延迟至此才到达 Server。
LateAttach(c) ==
  /\ st[c] = "pipe" /\ ~(tip[c[1]] = "trying" /\ Mine(c[1]) = c) /\ abandons > 0 /\ Enter(c, "wait")
  /\ KeepConn /\ UNCHANGED <<knows, focus, typing, tip, cur, victim, unclean, own, abandons>>
\* 收到 Attached 确认；在此之前 TIP 尚不知晓自己已接入。
RecvAttached(t) ==
  /\ tip[t] = "trying" /\ st[Mine(t)] = "open"
  /\ tip' = [tip EXCEPT ![t] = "up"] /\ knows' = [knows EXCEPT ![t] = TRUE]
  /\ UNCHANGED <<focus, typing, cur, conn, victim, unclean, own, abandons>>

\* 输入消息与 Sync 均携带当前焦点状态；I/O 线程收到后立即登记，并将任务提交给引擎队列。
Send(t, composing) ==
  LET c == Mine(t) IN
  /\ tip[t] = "up" /\ st[c] = "open"
  /\ seen' = [seen EXCEPT ![c] = IF focus = t THEN "yes" ELSE "no"]
  /\ comp' = [comp EXCEPT ![c] = composing]
  /\ work' = [work EXCEPT ![c] = IF @ = 0 THEN 1 ELSE @]
  /\ UNCHANGED <<knows, focus, tip, cur, st, age, victim, unclean, own, abandons>>
Type(t) == /\ focus = t /\ work[Mine(t)] = 0
           /\ typing' \in BOOLEAN /\ Send(t, typing')
Report(t) ==
  /\ t \notin Hold /\ UNCHANGED typing
  /\ \/ seen[Mine(t)] # (IF focus = t THEN "yes" ELSE "no")
     \/ comp[Mine(t)] # (focus = t /\ typing)
  /\ Send(t, focus = t /\ typing)

\* TIP 感知到连接已被关闭或被 Server 拒绝。
Learn(t) ==
  /\ tip[t] # "down" /\ st[Mine(t)] \in {"closing", "gone"}
  /\ tip' = [tip EXCEPT ![t] = "down"] /\ typing' = (typing /\ focus # t)
  /\ UNCHANGED <<knows, focus, cur, conn, victim, unclean, own, abandons>>

\* TIP 主动断开连接且 Server 立即感知（例如停用输入法或宿主进程退出）。
Leave(t) ==
  /\ tip[t] = "up" /\ st[Mine(t)] = "open"
  /\ tip' = [tip EXCEPT ![t] = "down"] /\ typing' = (typing /\ focus # t)
  /\ Enter(Mine(t), "closing") /\ unclean' = unclean \cup {Mine(t)}
  /\ victim' = victim \ {Mine(t)}
  /\ Fresh(Mine(t)) /\ UNCHANGED <<knows, focus, cur, own, abandons>>

\* 连接停滞后 TIP 主动重建连接，而 Server 误以为旧连接仍在使用（握手阶段同样可能发生）。
Abandon(t) ==
  /\ abandons < MaxAbandon /\ abandons' = abandons + 1
  /\ tip[t] # "down" /\ st[Mine(t)] \in {"pipe", "wait", "open"}
  /\ tip' = [tip EXCEPT ![t] = "down"] /\ typing' = (typing /\ focus # t)
  /\ UNCHANGED <<knows, focus, cur, conn, victim, unclean, own>>

----------------------------------------------------------------------------
\* Server：接入控制

Accept(c) ==
  /\ st[c] = "knock" /\ Pending < PendingCap
  /\ "StopAccept" \in Bugs => Used < Cap
  /\ Enter(c, "pipe")
  /\ KeepConn /\ UNCHANGED <<knows, focus, typing, tip, cur, victim, unclean, own, abandons>>

CanOpen(t) == \/ own[t] # -1 \/ Cardinality(Sessions) < SessionCap
              \/ \E s \in Sessions : own[s] = Nobody

\* session 数量达到上限时，驱逐一个已处于断线状态的 session（不区分断线时长）。
Admit(c) ==
  LET t == c[1] IN
  /\ st[c] = "wait" /\ (Used < Cap \/ "OverCap" \in Bugs)
  /\ CanOpen(t) /\ st[Other(c)] # "open" /\ ~Late(c)
  /\ \/ /\ own[t] # -1 \/ Cardinality(Sessions) < SessionCap
        /\ own' = [own EXCEPT ![t] = c[2]]
     \/ /\ own[t] = -1 /\ Cardinality(Sessions) >= SessionCap
        /\ \E s \in Sessions : /\ own[s] = Nobody
                               /\ own' = [own EXCEPT ![s] = -1, ![t] = c[2]]
  /\ Enter(c, "open")
  /\ KeepConn /\ UNCHANGED <<knows, focus, typing, tip, cur, victim, unclean, abandons>>

\* 各过渡阶段均有时间上限；knock 阶段由 TIP 自行计时，其余阶段由 Server 计时。
Limit(s) == CASE s = "knock" -> KnockT [] s = "pipe" -> HandshakeT
              [] s = "wait" -> AdmitT [] s \in {"closing", "dropping"} -> CloseT [] OTHER -> 0
Timed(c)   == st[c] \in {"knock", "pipe", "wait", "closing", "dropping"}
Expired(c) == /\ Timed(c) /\ age[c] >= Limit(st[c])
              /\ ~("NoHandshakeLimit" \in Bugs /\ st[c] = "pipe")
Reject(c) ==
  /\ st[c] \in {"knock", "pipe", "wait"} /\ Expired(c) /\ Enter(c, "gone") /\ "NoReject" \notin Bugs
  /\ KeepConn /\ UNCHANGED <<knows, focus, typing, tip, cur, victim, unclean, own, abandons>>

----------------------------------------------------------------------------
\* Server：连接槽位回收

Waiting == {c \in InState({"wait"}) : Used >= Cap /\ InState({"closing"}) = {}}
Select(c) ==
  /\ Waiting # {} /\ victim = {} /\ "NoReclaim" \notin Bugs
  /\ Idle(c) \/ ("ForceActive" \in Bugs /\ st[c] = "open")
  /\ victim' = {c}
  /\ UNCHANGED <<knows, focus, typing, tip, cur, conn, unclean, own, abandons>>

\* 闲置核对与连接撤销在同一把锁内原子完成，避免漏判刚刚到达的新消息。
StillIdle(c) == Idle(c) \/ ("StaleChoice" \in Bugs /\ st[c] = "open")
                \/ ("ForceActive" \in Bugs /\ st[c] = "open")
Close(c) == /\ Enter(c, "closing") /\ Fresh(c) /\ unclean' = unclean \cup {c} /\ victim' = victim \ {c}
Reclaim(c) ==
  /\ c \in victim /\ StillIdle(c) /\ Waiting # {} /\ Close(c)
  /\ UNCHANGED <<knows, focus, typing, tip, cur, own, abandons>>
Spare(c) ==
  /\ c \in victim /\ (~StillIdle(c) \/ Waiting = {}) /\ victim' = {}
  /\ UNCHANGED <<knows, focus, typing, tip, cur, conn, unclean, own, abandons>>
Supersede(c) ==
  /\ Superseded(c) /\ Close(c)
  /\ UNCHANGED <<knows, focus, typing, tip, cur, own, abandons>>
\* 新连接已成功接入后，旧连接的 Attach 才延迟到达：不分配正式槽位，直接丢弃关闭。
Drop(c) ==
  /\ Late(c) /\ Enter(c, "dropping")
  /\ KeepConn /\ UNCHANGED <<knows, focus, typing, tip, cur, victim, unclean, own, abandons>>
\* Server 最终感知到 TIP 已经离开。
Left(c) == st[c] = "open" /\ ~(tip[c[1]] # "down" /\ Mine(c[1]) = c)
Notice(c) ==
  /\ Notices /\ Left(c) /\ Close(c)
  /\ UNCHANGED <<knows, focus, typing, tip, cur, own, abandons>>

\* 完成底层连接关闭，此时才真正归还占用的槽位。
Release(c) ==
  /\ st[c] \in {"closing", "dropping"} /\ Enter(c, "gone") /\ KeepConn
  /\ UNCHANGED <<knows, focus, typing, tip, cur, victim, unclean, own, abandons>>

----------------------------------------------------------------------------
\* Server：引擎线程

Engine(c) ==
  /\ st[c] = "open" /\ work[c] > 0
  /\ work' = [work EXCEPT ![c] = IF @ >= LastStep THEN 0 ELSE @ + 1]
  /\ UNCHANGED <<knows, focus, typing, tip, cur, st, age, seen, comp, victim, unclean, own, abandons>>

\* 断线清理通知排队等待引擎线程处理，此时该 session 可能已经被新连接接管。
Clean(c) ==
  /\ c \in unclean /\ unclean' = unclean \ {c}
  /\ own' = IF own[c[1]] = c[2] \/ ("CleanBySession" \in Bugs /\ own[c[1]] # -1)
            THEN [own EXCEPT ![c[1]] = Nobody] ELSE own
  /\ UNCHANGED <<knows, focus, typing, tip, cur, conn, victim, abandons>>
\* 已断线 session 的租约过期，发生时间不限。
Expire(t) ==
  /\ own[t] = Nobody /\ own' = [own EXCEPT ![t] = -1]
  /\ UNCHANGED <<knows, focus, typing, tip, cur, conn, victim, unclean, abandons>>

----------------------------------------------------------------------------
\* 无需等待外部条件即可立即推进的操作（断线清理通知除外，允许延迟处理）
Prompt(c) == \/ Accept(c) \/ Admit(c) \/ Select(c) \/ Reclaim(c) \/ Spare(c)
             \/ Supersede(c) \/ Drop(c) \/ Engine(c)
Urgent == \/ \E c \in Conns : Expired(c) \/ ENABLED Prompt(c)
          \/ \E t \in Tips : ENABLED SendAttach(t) \/ ENABLED RecvAttached(t)
Tick ==
  /\ ~Urgent /\ \E c \in Conns : Timed(c)
  /\ age' = [c \in Conns |-> IF Timed(c) THEN age[c] + 1 ELSE age[c]]
  /\ UNCHANGED <<knows, focus, typing, tip, cur, st, seen, comp, work, victim, unclean, own,
                 abandons>>

Tip(t) == SendAttach(t) \/ RecvAttached(t) \/ Report(t) \/ Learn(t)
Next == \/ MoveFocus \/ Tick
        \/ \E t \in Tips : Connect(t) \/ Tip(t) \/ Type(t) \/ Leave(t) \/ Abandon(t) \/ Expire(t)
        \/ \E c \in Conns : Prompt(c) \/ Reject(c) \/ Notice(c) \/ Release(c) \/ Clean(c) \/ LateAttach(c)
Spec == Init /\ [][Next]_vars
\* 不对用户打字、主动断线和租约过期作公平性假设，只假设同一时刻内不会发生无限次操作，因此只要时钟反复具备条件就会推进。
\* TIP 具备强公平重试能力：只要反复有机会发起连接，就一定会尝试连接。
Fair == /\ Spec /\ SF_vars(Tick)
        /\ WF_vars(\E c \in Conns : Engine(c))
        /\ WF_vars(\/ \E c \in Conns : \/ Accept(c) \/ Admit(c) \/ Reject(c) \/ Select(c)
                                        \/ Reclaim(c) \/ Spare(c) \/ Supersede(c) \/ Drop(c) \/ Release(c)
                   \/ \E t \in Tips : SendAttach(t) \/ RecvAttached(t))
        /\ WF_vars(\E c \in Conns : Clean(c)) /\ WF_vars(\E c \in Conns : Notice(c))
        /\ WF_vars(\E t \in Tips : Learn(t))
        /\ \A t \in Tips : SF_vars(Connect(t)) /\ SF_vars(Report(t))

----------------------------------------------------------------------------
\* A1. 各类资源槽位均不超限：尚未关闭完毕的连接仍计入占用，且预建的 Named Pipe 实例最多只有一个。
CapacityBounded ==
  /\ Used <= Cap /\ Pending <= PendingCap /\ Cardinality(InState({"knock"})) <= 1
  /\ Cardinality(Sessions) <= SessionCap

\* A2. 主动回收发生的瞬间仍满足全部闲置条件：已失焦、无 composition 且无任何未完成任务。
ReclaimOnlyIdle ==
  [][\A c \in victim : st[c] = "open" /\ st'[c] = "closing" /\ tip' = tip
       => Idle(c) \/ Superseded(c) \/ Left(c)]_vars

\* A3. 每个 session 至多对应一条活跃连接，且任何活跃连接必然持有对应的 session。
OneSessionOwner == \A c \in Conns : st[c] = "open" => st[Other(c)] # "open" /\ own[c[1]] = c[2]

\* A4. 每次接入尝试的每个过渡阶段以及连接关闭阶段均有明确时间上限。
AttemptEnds == \A c \in Conns : st[c] \notin {"gone", "open"} => age[c] <= Limit(st[c])

\*     由于时钟在达到期限时会停止推进，仅靠 A4 不能说明超时后必然有后续动作，因此需额外验证最终会结束。
AttemptEventuallyEnds ==
  \A c \in Conns : (st[c] \in {"knock", "pipe", "wait"}) ~> (st[c] \in {"open", "dropping", "gone"})

\* A5. 持续保持焦点的 TIP 最终一定能成功接入。各 TIP 完全对称，仅验证编号 1 即可。
EventuallyAdmitted == <>[](focus = 1) => []<>(tip[1] = "up" /\ st[Mine(1)] = "open")

----------------------------------------------------------------------------
\* 可达性探针
NeverReclaimed == [][~(\E c \in Conns : c \in victim /\ st'[c] = "closing" /\ Idle(c))]_vars
\* 选定待回收连接后，该连接又重获焦点或收到新输入，因此取消回收
NeverSpared == ~(\E c \in victim : st[c] = "open" /\ seen[c] = "yes" /\ Waiting # {})
\* 新连接已接管 session 后，旧连接的断线清理通知才被引擎处理
NeverLateClean == ~(\E c \in unclean : own[c[1]] = 1 - c[2])
NeverRejected == ~(\E c \in InState({"wait"}) : Expired(c))
NeverHandshakeEnds == ~(\E c \in InState({"pipe"}) : Expired(c))
NeverEvicts == [][~(\E s, t \in Tips : own[s] = Nobody /\ own'[s] = -1 /\ own[t] = -1 /\ own'[t] \in {0, 1})]_vars
NeverSuperseded == ~(\E c \in Conns : Superseded(c) /\ Left(c))
NeverSelfUnknown == ~(\E c \in Conns : Superseded(c) /\ ~knows[c[1]])
NeverDropped == InState({"dropping"}) = {}
=============================================================================
