FNR == NR {
  if (substr($0, 1, 3) == "SF:") {
    sf = substr($0, 4)
    if (index(sf, root) == 1) {
      sf = substr(sf, length(root) + 1)
    }
  } else if (substr($0, 1, 3) == "DA:") {
    split(substr($0, 4), a, ",")
    key = sf ":" a[1]
    exec_line[key] = 1
    hits[key] = a[2] + 0
  }
  next
}

/^\+\+\+ b\// {
  cur = substr($0, 7)
  next
}

/^@@ / {
  if (match($0, /\+[0-9]+(,[0-9]+)?/)) {
    spec = substr($0, RSTART + 1, RLENGTH - 1)
    n = split(spec, p, ",")
    start = p[1] + 0
    count = (n == 2) ? (p[2] + 0) : 1
    for (i = 0; i < count; i++) {
      ln = start + i
      key = cur ":" ln
      if (key in exec_line) {
        tot++
        if (hits[key] > 0) {
          cov++
        } else if (uncov_n < 25) {
          uncov[uncov_n++] = key
        }
      }
    }
  }
}

END {
  pct = (tot > 0) ? (cov * 100.0 / tot) : 100.0
  printf "%d %d %.2f\n", cov + 0, tot + 0, pct
  for (i = 0; i < uncov_n; i++) {
    printf "UNCOV %s\n", uncov[i]
  }
}
