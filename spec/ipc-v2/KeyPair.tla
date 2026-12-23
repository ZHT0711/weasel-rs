------------------------------ MODULE KeyPair ------------------------------
(***************************************************************************)
(* 单个物理键的按下、自动重复与释放，在宿主一侧必须严格成对：在同一次按住  *)
(* 期间，只要向宿主透传过任意一次按下（包括自动重复），释放时就必须也透传  *)
(* 给宿主，否则宿主会一直认为该键处于按下状态（卡键）。                    *)
(*                                                                         *)
(* 每次按下是拦截还是透传由 WeaselIpc 决定，本模块将其抽象为任意非确定性   *)
(* 选择。引擎一侧的按键配对则由 WeaselIpc 负责，见 KeysFresh 与 WholePress。*)
(***************************************************************************)
EXTENDS Integers
CONSTANTS MaxDown, Bugs
VARIABLES
  held, downs,
  toHost,     \* 本次按住期间，宿主是否收到过至少一次按下
  lastToHost, \* 最近一次按下是否透传给了宿主
  host,       \* 宿主当前认为该物理键是否处于按下状态
  stray       \* 宿主是否收到过没有对应按下的孤立释放事件
vars == <<held, downs, toHost, lastToHost, host, stray>>

Init == /\ held = FALSE /\ downs = 0 /\ toHost = FALSE /\ lastToHost = FALSE
        /\ host = FALSE /\ stray = FALSE

\* 按键按下或按住触发的自动重复。
Down == \E pass \in BOOLEAN :
  /\ downs < MaxDown /\ downs' = downs + 1 /\ held' = TRUE
  /\ toHost' = (toHost \/ pass) /\ lastToHost' = pass /\ host' = (host \/ pass)
  /\ UNCHANGED stray

Up ==
  /\ held /\ held' = FALSE
  /\ LET pass == CASE "FollowLastDown" \in Bugs -> lastToHost
                   [] "AlwaysPassUp" \in Bugs -> TRUE
                   [] OTHER -> toHost
     IN host' = (host /\ ~pass) /\ stray' = (stray \/ (pass /\ ~host))
  /\ toHost' = FALSE /\ lastToHost' = FALSE
  /\ UNCHANGED downs

Next == Down \/ Up
Spec == Init /\ [][Next]_vars

NothingStuck == ~held => ~host
NoStrayUp    == ~stray
=============================================================================
