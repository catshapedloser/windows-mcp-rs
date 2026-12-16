#!/bin/bash
# Only local text-to-file. Does not play sound or open a microphone.
set -euo pipefail
umask 077
mkdir -p "$1"
cd "$1"
: > demo.pcm;: >demo.tsv
piece(){
  local before=$(stat -f %z demo.pcm)
  say -v Samantha -r "$1" -o "turn-$before.aiff" "$2"
  ffmpeg -v error -nostdin -i "turn-$before.aiff" -f s16le -ac 1 -ar 16000 - >>demo.pcm
  printf "%d\t%d\t%s\n" $((before/32)) $(( $(stat -f %z demo.pcm) / 32)) "$2" >>demo.tsv
  dd if=/dev/zero bs=$(($3*32)) count=1 >>demo.pcm 2>/dev/null
}
piece 173 "Find scanner, actually find printer instead." 730
piece 180 "Read the first one." 1050
piece 185 "Draft a reply to the first one." 2000
piece 178 "Make it shorter." 2020
piece 180 "Check inventory." 990
piece 185 "Find the scanner repair request." 660
piece 180 "Summarize that." 1880
piece 171 "Take a note, the parts desk closes at five." 1090
piece 176 "Actually, the desk closes at four." 1090
piece 173 "Send the message." 2010
ffmpeg -nostdin -v error -y -f s16le -ar 16000 -ac 1 -i demo.pcm -c:a pcm_s16le demo.wav
wc -l demo.tsv
