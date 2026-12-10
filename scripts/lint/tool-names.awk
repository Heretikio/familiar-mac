# Flags Familiar text that spells a shipped tool by its Mac name instead of
# going through fm_proto::os (TOOL_PREFIX in a format string, or localize()).
BEGIN { n = split(TOOLS, t, " "); for (i = 1; i <= n; i++) ship[t[i]] = 1 }
FNR == 1 { intest = 0; prev = "" }
/^#\[cfg\(test\)\]/ { intest = 1 }
{
  line = $0
  if (intest || line ~ /^[ \t]*\/\//) { prev = line; next }
  if (line ~ /localize\(/ || prev ~ /localize\($/ || prev ~ /localize\([^)]*$/ && prev !~ /"/) { prev = line; next }
  if (line ~ /const [A-Z_]+: &str/ || prev ~ /const [A-Z_]+: &str =$/) { prev = line; next }
  s = line
  while (match(s, /mac_[a-z_]+/)) {
    tok = substr(s, RSTART, RLENGTH)
    before = substr(s, 1, RSTART - 1)
    pc = substr(before, length(before), 1)
    q = gsub(/"/, "\"", before)
    if (ship[tok] && pc !~ /[A-Za-z0-9_]/ && q % 2 == 1 && line !~ /fn mac_|self\.mac_|find\("mac_|== "mac_|=> "mac_|Some\("mac_|"tool": "mac_/) {
      printf "%s:%d: %s\n", FILENAME, FNR, line
      break
    }
    s = substr(s, RSTART + RLENGTH)
  }
  prev = line
}
