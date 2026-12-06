#!/bin/bash
# render_set.sh <binary> <outdir> : renders each Salamander name with matching midi/velocity
BIN=$1; OUT=$2
declare -A V=([4]=40 [8]=70 [12]=95 [16]=125)
declare -A N=([C]=0 [C#]=1 [D]=2 [D#]=3 [E]=4 [F]=5 [F#]=6 [G]=7 [G#]=8 [A]=9 [A#]=10 [B]=11)
while read name; do
  [[ $name =~ ^([A-G]#?)([0-9])v([0-9]+)$ ]] || continue
  midi=$(( 12*(${BASH_REMATCH[2]}+1) + ${N[${BASH_REMATCH[1]}]} ))
  echo "$BIN $OUT/$name.wav 0 $midi ${V[${BASH_REMATCH[3]}]} 13 14 dry"
done < <(ls "${SAL_DIR:-work/sal}" | sed -n "s/\.flac$//p")
