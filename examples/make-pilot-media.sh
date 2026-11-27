#!/bin/sh
set -eu

dir=${1:-pilot-media}
mkdir "$dir"
mkdir "$dir/Album"

cat > "$dir/sample.en.srt" <<'SRT'
1
00:00:03,000 --> 00:00:10,000
BuiMediaCave subtitle test.

2
00:00:25,000 --> 00:00:35,000
The Dolby track plays a lower tone than the DTS track.
SRT

ffmpeg -hide_banner -loglevel error -n \
  -f lavfi -i 'testsrc2=size=640x360:rate=24' \
  -f lavfi -i 'sine=frequency=330:sample_rate=48000' \
  -t 60 -c:v libx264 -preset ultrafast -pix_fmt yuv420p -c:a aac \
  -movflags +faststart "$dir/baseline.mp4"

ffmpeg -hide_banner -loglevel error -n \
  -f lavfi -i 'smptebars=size=640x360:rate=24' \
  -f lavfi -i 'aevalsrc=0.06*sin(2*PI*440*t)|0.06*sin(2*PI*440*t)|0|0|0|0:s=48000:c=5.1' \
  -f lavfi -i 'aevalsrc=0.06*sin(2*PI*660*t)|0.06*sin(2*PI*660*t)|0|0|0|0:s=48000:c=5.1' \
  -i "$dir/sample.en.srt" \
  -map 0:v -map 1:a -map 2:a -map 3:s -t 60 \
  -c:v libx264 -preset ultrafast -pix_fmt yuv420p \
  -c:a:0 ac3 -b:a:0 448k -c:a:1 dca -b:a:1 768k -strict -2 \
  -metadata:s:a:0 'title=Dolby Digital 5.1' -disposition:a:0 default \
  -metadata:s:a:1 'title=DTS 5.1' -disposition:a:1 0 \
  -c:s srt -metadata:s:s:0 language=eng -disposition:s:0 default \
  "$dir/two-tracks.mkv"

ffmpeg -hide_banner -loglevel error -n -i "$dir/baseline.mp4" \
  -frames:v 1 -update 1 "$dir/Album/Patterns.jpg"
ffmpeg -hide_banner -loglevel error -n -i "$dir/two-tracks.mkv" \
  -frames:v 1 -update 1 "$dir/Album/Color bars.jpg"
