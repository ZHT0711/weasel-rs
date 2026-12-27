----------------------------- MODULE RustLayout -----------------------------
EXTENDS TsfGeometry, TLC

Export ==
  LET decision == IF After = <<"retain">> THEN "retain" ELSE After
  IN PrintT("TSF_LAYOUT " \o ToString(<<sample, Before, decision>>))
=============================================================================
