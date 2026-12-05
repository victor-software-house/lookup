def ere_escape:
  gsub("(?<c>[\\\\.^$*+?()\\[\\]{}|])"; "\\\(.c)");

def strip_slashes:
  sub("^(\\./)+"; "") | sub("^/+"; "") | sub("/+$"; "");

def expand_braces:
  if test("\\{[^{}]+\\}") then
    capture("^(?<pre>.*?)\\{(?<body>[^{}]+)\\}(?<post>.*)$")
    | .pre as $pre | .post as $post
    | (.body | split(",")[])
    | ($pre + . + $post)
    | expand_braces
  else
    .
  end;

def glob_to_ere:
  strip_slashes
  | expand_braces
  | (split("")) as $ch
  | ($ch | length) as $len
  | reduce range(0; $len) as $i (
      { out: "", skip: 0 };
      if .skip > 0 then
        .skip -= 1
      elif $i + 2 < $len and $ch[$i] == "*"
        and $ch[$i + 1] == "*" and $ch[$i + 2] == "/" then
        .out += "(.*/)?" | .skip = 2
      elif $i + 1 < $len and $ch[$i] == "*" and $ch[$i + 1] == "*" then
        .out += ".*" | .skip = 1
      elif $ch[$i] == "*" then
        .out += "[^/]*"
      elif $ch[$i] == "?" then
        .out += "[^/]"
      else
        .out += ($ch[$i] | ere_escape)
      end
    )
  | .out;

[$globs[] | select(length > 0) | glob_to_ere] as $glob_res
| ($glob_res | map("^(" + . + ")$")) as $glob_checks
| [
    split("\u0000")[]
    | select(length > 0)
    | strip_slashes
    | select(. as $p | ($glob_checks | any(. as $re | $p | test($re))) | not)
    | ere_escape
  ] as $header_res
| ($glob_res + $header_res | unique)
| if length == 0 then
    ""
  else
    (
      [$root, $pwd]
      | map(sub("/+$"; ""))
      | unique
      | map(ere_escape + "/")
      | join("|")
    ) as $roots
    | "^(" + $roots + ")?(" + join("|") + ")$"
  end
