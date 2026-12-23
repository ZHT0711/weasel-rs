-------------------------- MODULE CandidateWindow --------------------------
(***************************************************************************)
(* 候选窗的显示、续租与隐藏模型。目标是在 composition 结束后候选窗不残留、 *)
(* 在 composition 期间不闪烁，且不依赖 Server 或 TIP 进程一直存活。        *)
(*                                                                         *)
(*   TIP --(IoT)--> Server 的 I/O 线程 --(DrawT)--> Renderer               *)
(*                                                                         *)
(* 所有发往 Renderer 的指令均由 Server 的 I/O 线程统一发送，引擎只提供快照：*)
(*   - I/O 线程一旦收到取消水位或感知到连接断开，立即发送隐藏指令，无需    *)
(*     等待引擎线程处理到该位置；                                          *)
(*   - 引擎提交的快照先与当前取消水位比对，已取消的直接丢弃；              *)
(*   - 续租由 I/O 线程定时发送，因此引擎繁忙不会导致候选窗闪烁。若引擎     *)
(*     卡死，TIP 会在本地期限内放弃等待并发送取消。                        *)
(* Renderer 可能乱序处理收到的消息，因此每条消息都携带递增编号；Renderer   *)
(* 会记录最新的隐藏水位，拒绝显示更旧的内容。断线隐藏后即使恢复同一 session，*)
(* 也会分配新的编号视为一次新的 composition。                              *)
(* 租约有效期（LeaseT）仅用于兜底 Server 进程崩溃或彻底挂起的情形。如果    *)
(* TIP 与 Server 之间的连接发生停滞，Server 会继续续租，需等到 TIP 主动    *)
(* 重建连接后，Server 才能得知原 composition 已结束。                      *)
(* 对应的显示资格判定为 WeaselIpc 中的 Licensed，由 CandidatesCurrent 验证。*)
(***************************************************************************)
EXTENDS Integers, FiniteSets
CONSTANTS
  MaxSeg,    \* composition 段数上限；每段 composition 用一个严格递增的编号表示
  LeaseT,    \* 租约有效期；到期未续租时由 Renderer 自动隐藏候选窗
  RefreshT,  \* I/O 线程发送续租消息的周期
  IoT,       \* 消息从 TIP 到达 Server I/O 线程并完成处理的时间上限
  DrawT,     \* 消息从 Server 到达 Renderer 并完成处理的时间上限
  LinkT,     \* 连接停滞时，TIP 主动重建连接从而间接通知 Server 的时间上限
  MaxStall,  \* 连接发生停滞的次数上限（0 或 1）
  Bugs
Segs == 1..MaxSeg
VARIABLES
  seg, typing,       \* TIP 状态：最近一段 composition 编号，以及该段是否仍在进行
  server,            \* Server 进程是否存活
  eng, snap,         \* 引擎当前处理到的段编号；已交给 I/O 线程但尚未发出的快照编号（0 表示无）
  known, live,       \* I/O 线程状态：已知的最新取消水位；当前正在显示并续租的段编号（0 表示无）
  tKnow, tRefresh,   \* 取消消息在传输途中的已耗时；距离上次续租已过去的时间
  wire,              \* 发往 Renderer 的在途消息集合
  shown, gone, lease, \* Renderer 状态：当前显示的段编号（0 表示隐藏）、已知隐藏水位、当前租约已耗时
  over,              \* 每段 composition 结束后已经过的时间
  lost,              \* Server 崩溃时所处的段编号；之后新开始的段不受影响
  stalled,           \* 当前是否处于连接停滞状态（取消消息无法送达 Server）
  late,              \* 受连接停滞影响而延迟隐藏的最后一段编号
  beat               \* 每次时钟推进时翻转一次，用于检测时间活性
tipv == <<seg, typing>>
srvv == <<server, eng, snap, known, live, tKnow, tRefresh>>
renv == <<shown, gone, lease>>
obs  == <<over, lost, late>>
vars == <<tipv, srvv, wire, renv, obs, stalled, beat>>

Init == /\ seg = 0 /\ typing = FALSE /\ server = TRUE /\ eng = 0 /\ snap = 0
        /\ known = 0 /\ live = 0 /\ tKnow = 0 /\ tRefresh = 0 /\ wire = {}
        /\ shown = 0 /\ gone = 0 /\ lease = 0 /\ over = [s \in Segs |-> 0] /\ lost = 0
        /\ stalled = FALSE /\ late = 0 /\ beat = FALSE

Cancelled  == IF typing THEN seg - 1 ELSE seg     \* TIP 侧当前的取消水位
Msg(t, s)  == [t |-> t, s |-> s, age |-> 0]
\* 候选窗仍显示着已结束的 composition，且结束时间已超过 t
Lingers(t) == shown # 0 /\ shown <= Cancelled /\ over[shown] > t
LearnT     == IF stalled THEN LinkT ELSE IoT
Slow(s)    == stalled \/ s <= late

Begin == /\ ~typing /\ seg < MaxSeg /\ seg' = seg + 1 /\ typing' = TRUE
         /\ UNCHANGED <<srvv, wire, renv, obs, stalled>>
\* 上屏、取消、切换窗口，或宿主进程退出/崩溃而来不及发消息（断线同样会被 Server 感知）。
End   == /\ typing /\ typing' = FALSE
         /\ UNCHANGED <<seg, srvv, wire, renv, obs, stalled>>
\* 连接停滞：Server 依然存活且照常续租，但收不到该连接上的取消消息，也未感知到断线。
StallLink == /\ MaxStall > 0 /\ ~stalled /\ late = 0 /\ stalled' = TRUE
             /\ UNCHANGED <<tipv, srvv, wire, renv, obs>>

\* I/O 线程获知更新的取消水位后，立即发出隐藏指令。
Learn == /\ server /\ known < Cancelled /\ "HideByQueue" \notin Bugs
         /\ known' = Cancelled /\ tKnow' = 0
         /\ IF live # 0 /\ live <= known'
            THEN live' = 0 /\ wire' = wire \cup {Msg("hide", known')}
            ELSE UNCHANGED <<live, wire>>
         /\ stalled' = FALSE /\ late' = (IF stalled THEN seg ELSE late)
         /\ UNCHANGED <<tipv, server, eng, snap, tRefresh, renv, over, lost>>
\* 引擎处理可能滞后，此时产出的快照可能属于早已取消的旧 composition。
Compose == /\ server /\ \E s \in Segs : s >= eng /\ s <= seg /\ eng' = s /\ snap' = s
           /\ UNCHANGED <<tipv, server, known, live, tKnow, tRefresh, wire, renv, obs, stalled>>
Send == /\ server /\ snap # 0 /\ snap' = 0
        /\ IF snap > known \/ "SendStale" \in Bugs
           THEN /\ live' = snap /\ tRefresh' = 0 /\ wire' = wire \cup {Msg("show", snap)}
           ELSE UNCHANGED <<live, tRefresh, wire>>
        /\ UNCHANGED <<tipv, server, eng, known, tKnow, renv, obs, stalled>>
Refresh == /\ server /\ live # 0 /\ tRefresh >= RefreshT /\ tRefresh' = 0
           /\ wire' = wire \cup {Msg("renew", live)}
           /\ UNCHANGED <<tipv, server, eng, snap, known, live, tKnow, renv, obs, stalled>>

\* Renderer 可以乱序处理在途消息，但已达到传输期限 DrawT 的消息必须优先处理。
Draw == \E m \in wire :
  /\ m.age >= DrawT \/ \A x \in wire : x.age < DrawT
  /\ wire' = wire \ {m}
  /\ LET fresh == (m.s > gone \/ "DrawStale" \in Bugs) /\ m.s >= shown IN
     CASE m.t = "hide" ->
            /\ gone' = (IF m.s > gone THEN m.s ELSE gone)
            /\ shown' = (IF shown <= m.s THEN 0 ELSE shown) /\ UNCHANGED lease
       [] m.t = "show" /\ fresh -> shown' = m.s /\ lease' = 0 /\ UNCHANGED gone
       [] m.t = "renew" /\ m.s = shown -> lease' = 0 /\ UNCHANGED <<shown, gone>>
       [] OTHER -> UNCHANGED renv
  /\ UNCHANGED <<tipv, srvv, obs, stalled>>
Expire == /\ shown # 0 /\ lease >= LeaseT /\ "NoLease" \notin Bugs /\ shown' = 0
          /\ UNCHANGED <<tipv, srvv, wire, gone, lease, obs, stalled>>

\* Server 崩溃后，之前已经发出的消息仍可能陆续到达 Renderer。
Die == /\ server /\ server' = FALSE /\ snap' = 0 /\ live' = 0 /\ tKnow' = 0
       /\ lost' = seg
       /\ stalled' = FALSE /\ late' = (IF stalled THEN seg ELSE late)
       /\ UNCHANGED <<tipv, eng, known, tRefresh, wire, renv, over>>
\* 新启动的 Server 没有任何旧 composition；TIP 也会随之取消本地 composition。
Replace == /\ ~server /\ server' = TRUE /\ typing' = FALSE /\ known' = seg /\ tRefresh' = 0
           /\ UNCHANGED <<seg, eng, snap, live, tKnow, wire, renv, obs, stalled>>

Limit    == IoT + DrawT + LeaseT
Max(a, b) == IF a > b THEN a ELSE b
MaxOver  == Max(Limit, LinkT + DrawT + LeaseT)
Tick ==
  /\ snap = 0 /\ beat' = ~beat
  /\ ~(server /\ known < Cancelled /\ tKnow >= LearnT /\ "HideByQueue" \notin Bugs)
  /\ ~(server /\ live # 0 /\ tRefresh >= RefreshT + IoT)
  /\ \A m \in wire : m.age < DrawT
  /\ ~(shown # 0 /\ lease >= LeaseT /\ "NoLease" \notin Bugs)
  /\ tKnow' = IF server /\ known < Cancelled /\ tKnow < LearnT THEN tKnow + 1 ELSE tKnow
  /\ tRefresh' = IF live # 0 /\ tRefresh < RefreshT + IoT THEN tRefresh + 1 ELSE tRefresh
  /\ wire' = {[m EXCEPT !.age = @ + 1] : m \in wire}
  /\ lease' = IF shown # 0 /\ lease < LeaseT THEN lease + 1 ELSE lease
  /\ over' = [s \in Segs |-> IF s <= Cancelled /\ over[s] <= MaxOver THEN over[s] + 1 ELSE over[s]]
  /\ UNCHANGED <<tipv, server, eng, snap, known, live, shown, gone, lost, late, stalled>>

Due  == (Learn \/ Send \/ Refresh \/ Draw \/ Expire) /\ UNCHANGED beat
Next == Tick \/ Due \/ ((Begin \/ End \/ Compose \/ Die \/ Replace \/ StallLink) /\ UNCHANGED beat)
\* 各类待办操作都需满足弱公平性：即使引擎不断提交新快照，也不能饿死取消通知或续租。
\* 用户不会在同一时刻内执行无限次操作，因此只要时钟反复具备推进条件，就必然推进。
Spec == Init /\ [][Next]_vars /\ SF_vars(Tick)
        /\ WF_vars(Learn /\ UNCHANGED beat)
        /\ WF_vars(Send /\ UNCHANGED beat)
        /\ WF_vars(Refresh /\ UNCHANGED beat)
        /\ WF_vars(Draw /\ UNCHANGED beat)
        /\ WF_vars(Expire /\ UNCHANGED beat)

\* composition 结束后，候选窗会在传输延迟内消失；只有在 Server 崩溃时仍在进行或更早的段，
\* 才需要额外等待一个租约有效期（LeaseT）由 Renderer 兜底隐藏。
\* 若连接发生停滞，Server 会继续续租导致有效期暂不触发，需等 TIP 重建连接后才能隐藏；
\* 如果 Server 恰好在此期间崩溃，则还需要再叠加一个租约有效期。
HiddenSoon == shown > lost => ~Lingers((IF Slow(shown) THEN LinkT ELSE IoT) + DrawT)
NoOrphan   == ~Lingers(IF Slow(shown) THEN MaxOver ELSE Limit)
LeaseIsEnough == ~Lingers(Limit)
\* Renderer 收到隐藏指令后，后续迟到的旧展示消息不会让候选窗重新闪现。
StaysHidden == shown = 0 \/ shown > gone
\* Server 正常、仍在 composition 且内容已显示时，候选窗不会因续租不及时而意外隐藏（闪烁）。
NoFlicker == [][(server /\ typing /\ shown = seg /\ live = seg)
                => shown' = shown]_vars
\* 确保时钟持续推进，上述时间上界才具有实际意义。
TimeAdvances == []<>beat /\ []<>~beat
\* 可达性探针：更换新 Server 后重新显示新 composition；隐藏指令先于更早的展示消息到达 Renderer
NeverServesAgain == ~(lost # 0 /\ shown > lost)
NeverOvertaken == ~(\E m \in wire : m.t = "show" /\ m.s <= gone)
=============================================================================
