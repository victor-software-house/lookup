BEGIN {
  lfloor = (lm > 0 ? lm "%" : "off")
  rfloor = (rm > 0 ? rm "%" : "off")
  dfloor = (dm > 0 ? dm "%" : "off")
  print "### Rust Coverage Summary"
  print ""
  print "| Metric | Covered | Total | Coverage | Floor |"
  print "|:--|--:|--:|--:|--:|"
  printf "| Workspace lines | %d | %d | %.2f%% | %s |\n", lc, lt, lp, lfloor
  printf "| Workspace regions | %d | %d | %.2f%% | %s |\n", rc, rt, rp, rfloor
  printf "| Workspace functions | %d | %d | %.2f%% | info |\n", fc, ft, fp
  if (dc == "true") {
    if (dtot > 0) {
      printf "| PR changed lines | %d | %d | %.2f%% | %s |\n", dcov, dtot, dpct, dfloor
    } else {
      printf "| PR changed lines | 0 | 0 | n/a | %s |\n", dfloor
    }
  }
}
