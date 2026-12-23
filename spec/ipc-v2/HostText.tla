------------------------------ MODULE HostText ------------------------------
(***************************************************************************)
(* TIP 与宿主应用之间的文本交互模型：涵盖 composition 文本的显示、上屏与   *)
(* 终止，且假设宿主可能拒绝任意一次编辑请求。                              *)
(*                                                                         *)
(* 输入法本质上是扩展键盘：选定候选词“啊”等价于按下了“啊”键。如果宿主拒绝  *)
(* 写入“啊”，输入法什么都不能送出，绝不能改送原始输入“a”——“a”是另一个截然 *)
(* 不同的按键，甚至可能触发宿主的快捷键。由于在 composition 期间“a”已经    *)
(* 显示在输入框中，仅仅停止发送是不够的，还必须主动将其清除。              *)
(***************************************************************************)
EXTENDS Integers, Sequences, FiniteSets
CONSTANTS
  N, MaxRefuse, Bugs,
  DropsEdits  \* 宿主是否可能丢弃 TIP 在 composition 终止回调中执行的编辑（例如 Chromium）
VARIABLES
  n,        \* 用户已按下的按键总数
  want,     \* TIP 当前维护的预编辑（preedit）内容
  q,        \* 等待宿主批准编辑会话的操作队列，按序执行
  doc,      \* 宿主文档中的正文；form 为 "conv"（引擎转换结果）或 "raw"（原始输入）
  shown,    \* 宿主输入框中当前仍处于 composition 状态的文本
  fate,     \* 下一次获准编辑时对残留 shown 的处置方式："live" 仍在 composition 中，
            \* "leave" 作为原始输入留下，"clear" 清除。操作被拒后只需记录处置方式，无需重试原操作
  picked,   \* 用户是否已对当前 preedit 执行选字，且引擎结果尚未返回
  conv,     \* 引擎已给出转换结果的按键集合
  gone,     \* 已执行选字但最终未获得引擎结果的按键集合
  kept,     \* 已决定以原始输入形式留框的按键集合（因切换窗口、放弃等待或重建 session）
  refusals,
  refused,  \* 在提交上屏或留框时被宿主拒绝的按键集合（仅显示更新被拒不影响后续上屏）
  \* 当宿主自行终止 composition 并丢弃 TIP 在回调中的编辑时，TIP 无法感知：
  leaked,   \*   因此意外留在文档中的原始 preedit
  voided,   \*   因此未能写入文档的按键
  moved,    \* 光标（插入点）最近一次移动时已按下的按键数
  late      \* 光标移动时因尚未写入文档而被丢弃的按键
vars == <<n, want, q, doc, shown, fate, picked, conv, gone, kept, refusals, refused,
          leaked, voided, moved, late>>

Set(s)    == {s[i] : i \in 1..Len(s)}
As(ks, f) == [i \in 1..Len(ks) |-> [k |-> ks[i], form |-> f]]
Op(o, ks) == [op |-> o, ks |-> ks]
Form(o)   == IF o = "commit" THEN "conv" ELSE "raw"
Residue   == IF fate = "leave" THEN As(shown, "raw") ELSE <<>>

Init == /\ n = 0 /\ want = <<>> /\ q = <<>> /\ doc = <<>> /\ shown = <<>>
        /\ fate = "live" /\ picked = FALSE /\ conv = {} /\ gone = {}
        /\ kept = {} /\ refusals = 0 /\ refused = {}
        /\ leaked = {} /\ voided = {} /\ moved = 0 /\ late = {}

\* 选字之后的新按键会在 TIP 中排队，不改变当前 preedit，因此本模块无需单独建模。
Type == /\ ~picked /\ n < N /\ n' = n + 1 /\ want' = Append(want, n + 1)
        /\ q' = Append(q, Op("show", want'))
        /\ UNCHANGED <<doc, shown, fate, picked, conv, gone, kept, refusals, refused, leaked, voided, moved, late>>
Pick == /\ want # <<>> /\ ~picked /\ picked' = TRUE
        /\ UNCHANGED <<n, want, q, doc, shown, fate, conv, gone, kept, refusals, refused, leaked, voided, moved, late>>
\* 顶字上屏等场景下，未经过显式选字也可能直接产生转换结果。
Convert == /\ want # <<>> /\ want' = <<>> /\ conv' = conv \cup Set(want)
           /\ picked' = FALSE /\ q' = Append(q, Op("commit", want))
           /\ UNCHANGED <<n, doc, shown, fate, gone, kept, refusals, refused, leaked, voided, moved, late>>
Keep == /\ want # <<>> /\ ~picked /\ want' = <<>> /\ kept' = kept \cup Set(want)
        /\ q' = Append(q, Op("keep", want))
        /\ UNCHANGED <<n, doc, shown, fate, picked, conv, gone, refusals, refused, leaked, voided, moved, late>>
\* 已执行选字但未能获得结果：任何内容都不能留下，包括输入框中已经显示的 preedit。
Discard == /\ picked /\ picked' = FALSE /\ want' = <<>> /\ gone' = gone \cup Set(want)
           /\ q' = Append(q, IF "DiscardKeepsRaw" \in Bugs THEN Op("keep", want)
                             ELSE Op("clear", <<>>))
           /\ UNCHANGED <<n, doc, shown, fate, conv, kept, refusals, refused, leaked, voided, moved, late>>

\* 每次获准编辑会话时，先按 fate 处置上一段残留，再执行当前队首操作（操作会整体替换 composition 范围）。
Grant ==
  /\ q # <<>> /\ q' = Tail(q) /\ fate' = "live"
  /\ LET h == Head(q) IN
     IF h.op = "show" THEN shown' = h.ks /\ doc' = doc \o Residue
     ELSE /\ shown' = <<>>
          /\ doc' = doc \o Residue \o
               (IF "LoseCommit" \in Bugs /\ refusals > 0 THEN <<>> ELSE As(h.ks, Form(h.op)))
  /\ UNCHANGED <<n, want, picked, conv, gone, kept, refusals, refused, leaked, voided, moved, late>>

\* 队列中没有后续操作时，单独发起一次编辑请求以清理残留；若再次被拒，则等待下一次编辑机会。
Settle ==
  /\ q = <<>> /\ fate # "live"
  /\ doc' = doc \o Residue /\ shown' = <<>> /\ fate' = "live"
  /\ UNCHANGED <<n, want, q, picked, conv, gone, kept, refusals, refused, leaked, voided, moved, late>>

Refuse ==
  /\ refusals < MaxRefuse /\ refusals' = refusals + 1 /\ q # <<>>
  /\ refused' = IF Head(q).op \in {"commit", "keep"} THEN refused \cup Set(Head(q).ks)
                ELSE refused
  /\ LET h == Head(q) IN
     /\ q' = IF h.op = "commit" /\ "RawFallback" \in Bugs
             THEN <<Op("keep", h.ks)>> \o Tail(q) ELSE Tail(q)
     /\ fate' = IF shown = <<>> \/ fate # "live" THEN fate
                ELSE CASE h.op = "show" -> "live"
                       [] h.op = "keep" -> IF "ForgetComposition" \in Bugs THEN "live" ELSE "leave"
                       [] h.op = "commit" /\ "LeaveComposition" \in Bugs -> "leave"
                       [] OTHER -> "clear"
  /\ UNCHANGED <<n, want, doc, shown, picked, conv, gone, kept, leaked, voided, moved, late>>

\* 宿主自行终止 composition（例如用户点击别处），在终止回调中会向 TIP 提供写权限。
\* 已确定去向的内容在回调中立即按既定结果写入；其余未选字的 preedit 原样留下，已选字的则清除。
\* 回调结束后光标可能已经移到别处，因此不能把任何写入推迟到后续进行。
\* 如果宿主静默丢弃了回调中的编辑，原本显示的 preedit 就会残留在文档中。这是为了保留输入框内
\* 实时预览所接受的已知例外；TIP 仍将其视为已写入，不能重试，否则会造成重复输入。
\* 当时排在队列后面、尚未写入的内容也会一并丢失：如果留待后续写入，用户点击别处后内容会被写到错误位置。
RECURSIVE Written(_)
Written(i) == IF i = 0 THEN <<>>
              ELSE Written(i - 1) \o (IF q[i].op = "show" THEN <<>>
                                      ELSE As(q[i].ks, Form(q[i].op)))
Terminate == \E ignored \in (IF DropsEdits THEN BOOLEAN ELSE {FALSE}) :
  /\ shown # <<>> /\ shown' = <<>> /\ fate' = "live"
  /\ LET Finish(text) ==
           /\ doc' = doc \o (IF ignored THEN As(shown, "raw") ELSE text)
           /\ leaked' = (IF ignored THEN leaked \cup Set(shown) ELSE leaked)
           /\ voided' = (IF ignored THEN voided \cup {text[k].k : k \in 1..Len(text)}
                         ELSE voided)
     IN
     IF "TerminateRestoresRaw" \in Bugs
     THEN /\ Finish(As(shown, "raw")) /\ q' = <<>> /\ want' = <<>>
          /\ picked' = FALSE /\ UNCHANGED <<kept, gone>>
     ELSE IF "WriteElsewhere" \in Bugs /\ fate # "live"
     THEN Finish(Residue) /\ UNCHANGED <<q, want, picked, kept, gone>>
     ELSE /\ Finish(Residue \o Written(Len(q)) \o (IF picked THEN <<>> ELSE As(want, "raw")))
          /\ q' = <<>> /\ want' = <<>> /\ picked' = FALSE
          /\ gone' = (IF picked THEN gone \cup Set(want) ELSE gone)
          /\ kept' = (IF picked THEN kept ELSE kept \cup Set(want))
  /\ moved' = n
  /\ UNCHANGED <<n, conv, refusals, refused, late>>

\* 当前没有活跃的 composition 范围且用户移动了光标：TIP 已无法写回原位置，未写入的内容一律丢弃。
MoveCaret ==
  /\ shown = <<>> /\ n > moved /\ moved' = n
  /\ q' = <<>> /\ want' = <<>> /\ picked' = FALSE /\ gone' = gone \cup Set(want)
  /\ late' = late \cup UNION {Set(q[i].ks) : i \in {j \in 1..Len(q) : q[j].op # "show"}}
  /\ UNCHANGED <<n, doc, shown, fate, conv, kept, refusals, refused, leaked, voided>>

Next == \/ Type \/ Pick \/ Convert \/ Keep \/ Discard
        \/ Grant \/ Settle \/ Refuse \/ Terminate \/ MoveCaret
Spec == Init /\ [][Next]_vars /\ WF_vars(Grant) /\ WF_vars(Settle)

Raw  == {doc[i].k : i \in {j \in 1..Len(doc) : doc[j].form = "raw"}}
Conv == {doc[i].k : i \in {j \in 1..Len(doc) : doc[j].form = "conv"}}

\* 引擎已给出转换结果、或用户已执行过选字的按键，绝不会以原始输入形式写入正文；
\* 唯一的例外是宿主静默丢弃终止回调编辑导致自行残留（leaked）。
NoRawFallback == (Raw \ leaked) \cap (conv \cup gone) = {}
\* 反过来，决定以原始输入留框的按键也绝不会伪装成引擎转换结果写入。
NoGuess == Conv \subseteq conv
\* 光标移动之前按下的按键，绝不会写入到光标移动之后的新位置。
InPlace == [][moved' = moved => \A i \in (Len(doc) + 1)..Len(doc') : doc'[i].k > moved]_vars
\* 光标移动之前的 preedit 也不会显示到新位置，哪怕随后立即清除。
ShownInPlace == \A k \in Set(shown) : k > moved
InOrder == \A i \in 1..(Len(doc) - 1) : doc[i].k < doc[i + 1].k
\* 除了宿主显式拒绝、终止回调丢弃或光标移动丢弃的按键外，所有内容不丢不重。
NothingLost == q = <<>> /\ fate = "live" =>
  /\ Raw \subseteq kept \cup leaked /\ kept \ (refused \cup voided \cup late) \subseteq Raw
  /\ Conv \subseteq conv /\ conv \ (refused \cup voided \cup late) \subseteq Conv
\* 宿主恢复批准编辑后，已经结束的 composition 最终会被妥善清理，不会一直挂在输入框里。
Abandoned == shown # <<>> /\ want = <<>>
AbandonedSettles == Abandoned ~> ~Abandoned
\* 已知且接受的例外场景：宿主残留已选字的原始 preedit，或连同排在后面尚未写入的内容一并丢失
NeverLosesLater == voided \subseteq leaked
NeverLeaks   == Raw \cap (conv \cup gone) = {}
NeverResidue == ~(q = <<>> /\ fate = "clear")
=============================================================================
