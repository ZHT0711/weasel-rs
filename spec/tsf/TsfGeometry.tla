---------------------------- MODULE TsfGeometry ----------------------------
EXTENDS TsfLayout

\* GetTextExt 成功、无 HWND。宿主输入独立于 TIP 能否定位。
\* 裁剪不限制宽高。两次查询之间视图可以移动或隐藏。
\* 非负宽高是兼容性模型的输入范围，TSF 文档未逐项保证这些组合。
HiddenView == <<0,0,0,0>>
Views(coords) ==
  {<<l,t,r,b>> \in coords \X coords \X coords \X coords : l < r /\ t < b}
  \cup {HiddenView}
Samples(xs, ys, widths, heights, areas) ==
  xs \X ys \X widths \X heights \X BOOLEAN \X areas \X BOOLEAN

\* 小范围完整枚举，另取真实屏幕边界与负坐标供 Windows 逐项比对。
Small == Samples(-2..2, -2..2, 0..3, 0..3, Views(-1..1))
Desktop == Samples({-81,-80,-79,-1,0,1,79,80,2559,2560},
                   {-1,0,1,9,10,11,49,50,1527,1599,1600},
                   {0,1,2,13,2560}, {0,1,52},
                   {HiddenView, <<0,0,2560,1600>>, <<-80,10,80,50>>})

VARIABLE sample
SmallSpec == (LayoutInit /\ sample \in Small)
             /\ [][UNCHANGED <<system, sample>>]_<<system, sample>>
DesktopSpec == (LayoutInit /\ sample \in Desktop)
               /\ [][UNCHANGED <<system, sample>>]_<<system, sample>>

\* 前一步普通插入符或已验证的零高锚点。只观测第二步发布、隐藏或保留。
Box == <<sample[1], sample[2], sample[1]+sample[3], sample[2]+sample[4]>>
Area == sample[6]
Previous == sample[7]
Before == IF Previous THEN <<5,5,5,6>> ELSE <<5,5,5,25>>
Inside == Box[1] >= Area[1] /\ Box[1] < Area[3] /\ Box[2] >= Area[2] /\ Box[2] < Area[4]
Keep == Previous /\ Box # HiddenView /\ Area # HiddenView /\ ~Inside
After ==
  IF sample[4] > 0 THEN Box
  ELSE IF ("PointOnly" \in Bugs /\ sample[3] # 0) \/ ("RejectClipped" \in Bugs /\ sample[5])
       THEN <<>>
       ELSE IF Keep THEN <<"retain">> ELSE FirstAnchor(Box, Area)

\* 产品契约：可见视图不能仅因宽度或裁剪丢失锚点。
VisibleFallback == sample[4] = 0 /\ Area # HiddenView => After # <<>>
Placement ==
  IF sample[4] > 0 THEN After = Box
  ELSE IF Area = HiddenView THEN After = <<>>
  ELSE IF Inside THEN After = <<Box[1], Box[2], Box[3], Box[2]+1>>
  ELSE IF Previous /\ Box # HiddenView THEN After = <<"retain">>
  ELSE After = <<Area[1], Area[2], Area[1], Area[2]+1>>

\* 星露谷 WinDbg 观测。仅记录已通过前置检查的一次 MSCTF 内部路径，
\* 不把内部 cfCandForm[0].dwIndex 当成公开 API 的合法索引。
Stardew == [langid |-> 2052, candIndex |-> "0xFFFFFFFF", compStyle |-> 0,
            rect |-> <<2559,1527,2560,1527>>, clipped |-> FALSE]
MatchesCapture ==
  /\ Stardew.langid % 1024 = 4  \* PRIMARYLANGID(0x0804) = LANG_CHINESE
  /\ Stardew.candIndex = "0xFFFFFFFF" /\ Stardew.compStyle = 0  \* CFS_DEFAULT
  /\ Box = Stardew.rect /\ sample[5] = Stardew.clipped
\* 2560×1600 是测试视图假设，未观测到游戏的 GetScreenExt 返回值。
NeverStardew == ~(MatchesCapture /\ Area = <<0,0,2560,1600>> /\ ~Previous
                 /\ After = <<2559,1527,2560,1528>>)
=============================================================================
