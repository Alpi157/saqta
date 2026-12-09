#!/usr/bin/env bash
# Check the design models in docs/models with TLC. docs/models/expected.txt
# gives each config's outcome: "pass", or the one invariant TLC must report as
# violated first. An unlisted config, a listed config that is missing, a parse
# error, a deadlock or any other TLC error fails the check.
#
#   scripts/check-models.sh                              # downloads TLC into target/tla/
#   TLA2TOOLS=/path/to/tla2tools.jar scripts/check-models.sh
set -uo pipefail
root=$(git --no-optional-locks rev-parse --show-toplevel 2>/dev/null || (cd "$(dirname "$0")/.." && pwd))
cd "$root" || exit 2
version=1.7.4
sum=936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88
command -v java >/dev/null || { echo "java is missing: TLC needs Java 11 or later" >&2; exit 2; }
if [ -n "${TLA2TOOLS:-}" ]; then
  jar=$TLA2TOOLS
  [ -f "$jar" ] || { echo "TLA2TOOLS=$jar does not exist" >&2; exit 2; }
else
  jar=$root/target/tla/tla2tools-$version.jar
  if [ ! -f "$jar" ]; then
    mkdir -p "$(dirname "$jar")"
    curl -fsSL -o "$jar.part" "https://github.com/tlaplus/tlaplus/releases/download/v$version/tla2tools.jar" \
      || { rm -f "$jar.part"; echo "cannot download TLC $version" >&2; exit 2; }
    echo "$sum  $jar.part" | sha256sum -c --quiet - \
      || { rm -f "$jar.part"; echo "the download is not TLC $version" >&2; exit 2; }
    mv "$jar.part" "$jar"
  fi
fi
jar=$(cd "$(dirname "$jar")" && pwd)/$(basename "$jar")
echo "$sum  $jar" | sha256sum -c --quiet - || { echo "$jar is not TLC $version" >&2; exit 2; }
echo "TLC $version ($jar), $(java -version 2>&1 | grep -m1 ' version ')"

models=$root/docs/models
expected=$models/expected.txt
work=$root/target/tla/run
rm -rf "$work" && mkdir -p "$work" || exit 2
failed=0

listed=$(awk 'NF && $1 !~ /^#/ { print $1 }' "$expected" | sort)
present=$(cd "$models" && ls -1 -- *.cfg | sort)
if [ "$listed" != "$present" ]; then
  echo "FAIL  docs/models/expected.txt doesn't list exactly the .cfg files:"
  diff <(echo "$listed") <(echo "$present")
  failed=1
fi

while read -r cfg want _; do
  case $cfg in '' | '#'*) continue ;; esac
  name=${cfg%.cfg}
  module=${name%%-*}
  if [ ! -f "$models/$cfg" ] || [ ! -f "$models/$module.tla" ]; then
    echo "FAIL  $cfg: missing $cfg or $module.tla"; failed=1; continue
  fi
  # TLC writes next to the spec; run on copies so docs/models stays clean.
  dir=$work/$name
  mkdir -p "$dir" && cp "$models/$module.tla" "$models/$cfg" "$dir/"
  out=$work/$name.out
  (cd "$dir" && java -XX:+UseParallelGC -cp "$jar" tlc2.TLC -workers 1 \
      -metadir "$dir/states" -config "$cfg" "$module.tla") < /dev/null > "$out" 2>&1
  first=$(grep -m1 '^Error:' "$out")
  states=$(grep -oE '[0-9]+ distinct states found' "$out" | head -1)
  if [ "$want" = pass ]; then
    if [ -z "$first" ] && grep -q 'Model checking completed. No error has been found.' "$out"; then ok=1; else ok=0; fi
  else
    if [ "$first" = "Error: Invariant $want is violated." ]; then ok=1; else ok=0; fi
  fi
  if [ $ok = 1 ]; then
    printf 'ok    %-44s %-26s %s\n' "$cfg" "$want" "$states"
  else
    printf 'FAIL  %-44s expected %s; got: %s (full output: %s)\n' "$cfg" "$want" "${first:-no error}" "$out"
    failed=1
  fi
done < "$expected"
exit $failed
