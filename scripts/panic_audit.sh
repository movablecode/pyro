#!/usr/bin/env bash
# h-05 panic audit: list unwrap()/expect() OUTSIDE #[cfg(test)] regions.
# Each hit must be one of:
#   G  guarded invariant (an immediately preceding check makes None/Err impossible)
#   S  startup/environment fatal (window, event loop, LuaJIT, softbuffer): panic IS the UX
#   P  mutex-poison .lock().unwrap(): accepted std pattern
# Anything else is a defect: convert to Result + status message + regression test.
# Last full audit (h-05, v0.6.30): 40 non-test hits, all G/S/P. Proofs pinned:
# config::h05_fit_to_monitors_empty_and_unplugged_never_panics,
# buffer::h05_panic_audit_tests::move_lines_vertical_guarded_on_empty_buffer.
set -euo pipefail
cd "$(dirname "$0")/.."
for f in $(grep -rln --include='*.rs' 'unwrap()\|\.expect(' src/); do
  awk -v F="$f" '
    /#\[cfg\(test\)\]/ { intest=1 }
    intest {
      n=gsub(/{/,"{"); m=gsub(/}/,"}"); depth+=n-m
      if (depth<=0 && seen && (n>0||m>0)) { intest=0; depth=0; seen=0; next }
      if (n>0) seen=1
      next
    }
    /unwrap\(\)|\.expect\(/ { printf "%s:%d:%s\n", F, NR, $0 }
  ' "$f"
done
