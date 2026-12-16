#!/bin/bash
# Generate synthetic audio at varied rates. The recognizer only sees the PCM.
# Corpus timestamps are for an independent scorer, never the voice client.
set -euo pipefail
umask 077
dst=$1; seconds=$2
mkdir -p "$dst/words"
cd "$dst"
[[ ! -e program.wav ]] || exit 2
cat > prompts.tsv <<'TEXT'
find:scanner|Find the scanner.
find:printer|Actually find the printer instead.
read:printer|Read the first one.
reply:printer|Draft a reply to the first one.
short|Make it shorter.
find:scanner|Look for the scanner repair request.
summary:scanner|Summarize that.
stock|Check inventory.
note:parts|Take a note, the parts desk closes at five.
note:four|Actually the desk closes at four.
review|Send the message.
dismiss|Dismiss.
find:printer|Find scanner, actually find printer instead.
read:printer|Preview the first one.
status|What are you doing?
find:scanner|Search for scanner.
reply:scanner|Draft a reply.
note:printer|Write down the printer goes to the service desk after lunch.
stock|Check inventory.
dismiss|Close results.
find:printer|Show me the label printer.
find:scanner|No, use the scanner.
read:scanner|Read the first one.
review|Delete the file.
status|Show status.
TEXT
if [[ "$seconds" -ge 1800 ]]; then
# Longer conversational blocks, including directions that rely on prior context.
cat >> prompts.tsv <<'MORE'
find:printer|Please look for the printer.
summary:printer|Summarize the first one.
reply:printer|Draft a reply to that.
review|Don't send it.
short|Make that shorter.
find:scanner|Actually, show me the scanner request.
read:scanner|Preview that.
stock|Check inventory.
summary:scanner|Summarize this request.
reply:scanner|Reply to the first one.
dismiss|Close results.
note:printer|Take a note, bring the printer to the service desk after lunch.
note:parts|Change that to, the parts desk closes at five.
note:four|Actually, the parts desk closes at four.
review|Do not publish this.
status|What are you doing?
find:scanner|Find the printer, actually use the scanner instead.
read:scanner|Preview the first file.
find:printer|Search for the label printer.
reply:printer|Draft a reply to the first request.
short|Shorten it.
stock|Check the inventory.
review|Delete the request.
dismiss|Hide results.
status|Show status.
MORE
fi
# Render in advance. No system audio is played.
for rate in 175 211 191; do
 i=0
 while IFS='|' read -r expect prompt;do
  i=$((i+1)); file="words/$rate.$i"
  if [[ ! -s "$file.raw" ]]; then
   say -v Samantha -r "$rate" -o "$file.aiff" "$prompt"
   ffmpeg -nostdin -v error -y -i "$file.aiff" -ac 1 -ar 16000 -f s16le "$file.raw"
  fi
 done < prompts.tsv
done
n=0; pos=0; last=$((seconds*16000))
: > times.tsv
: > speech.pcm
while [[ "$pos" -lt "$last" ]];do
  for rate in 175 211 191;do
   i=0
   while IFS='|' read -r expect prompt;do
     i=$((i+1)); file="words/$rate.$i.raw"
     samples=$(( $(stat -f %z "$file") / 2 ))
     [[ "$((pos+samples))" -lt "$last" ]] || break 3
     n=$((n+1))
     case "$((n%6))" in
       0) gap=20000;; 1) gap=10400;; 2) gap=4800;; 3) gap=12000;; 4) gap=15680;; 5) gap=8320;;
     esac
     if [[ "$seconds" -ge 1800 && "$i" -ge 26 ]];then gap=$((gap/2)); fi
     printf '%d\t%d\t%d\t%s\t%s\t%d\n' "$n" "$((pos/16))" "$(((pos+samples)/16))" "$expect" "$prompt" "$rate" >> times.tsv
     cat "$file" >> speech.pcm
     dd if=/dev/zero bs=$((gap*2)) count=1 2>/dev/null >> speech.pcm
     pos=$((pos+samples+gap))
   done < prompts.tsv
  done
done
ffmpeg -nostdin -v error -y -f s16le -ar 16000 -ac 1 -i speech.pcm -af apad -t "$seconds" -c:a pcm_s16le program.wav
ffprobe -v quiet -show_entries format=duration -of csv=p=0 program.wav
wc -l times.tsv
