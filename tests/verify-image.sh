#!/usr/bin/env bash
set -euo pipefail
if ! command -v ffmpeg >/dev/null; then
  sudo apt-get update -qq
  sudo apt-get install -y --no-install-recommends ffmpeg
fi
fixtures="$(mktemp -d)"
cleanup() {
  if [[ "$?" != 0 ]]; then
    docker logs mediacave-smoke || true
  fi
  docker rm -f mediacave-standalone >/dev/null 2>&1 || true
  docker rm -fv mediacave-smoke >/dev/null 2>&1 || true
  rm -rf "$fixtures"
}
trap cleanup EXIT
sh examples/make-pilot-media.sh "$fixtures/media"
mkdir -p "$fixtures/film/T"
cp "$fixtures/media/two-tracks.mkv" "$fixtures/film/T/Test Film (2020).mkv"
for lang in da en vi es; do
  cp "$fixtures/media/sample.en.srt" "$fixtures/film/T/Test Film (2020).$lang.srt"
done
docker run -d --name mediacave-smoke \
  -p 127.0.0.1:8090:8090 \
  -e PGID=10001 -e MEDIACAVE_BASE_URL=http://127.0.0.1:8090 \
  --mount "type=bind,src=$fixtures/media,dst=/media,readonly" \
  --mount "type=bind,src=$PWD/examples/pilot.json,dst=/config/pilot.json,readonly" \
  --mount "type=bind,src=$fixtures/film,dst=/film,readonly" -e MEDIACAVE_FILM_DIR=/film \
  -v /state mediacave-release

curl --fail --silent --show-error --retry 10 --retry-all-errors --retry-delay 1 \
  http://127.0.0.1:8090/msx/start.json | jq -e '.name == "BuiMediaCave"'
curl --fail --silent --show-error --range 0-31 \
  http://127.0.0.1:8090/media/movie/two-tracks.mkv \
  | cmp - <(head -c 32 "$fixtures/media/two-tracks.mkv")
curl -fsS http://127.0.0.1:8090/media/subtitle/two-tracks/en.vtt | head -n 1 | grep -Fx WEBVTT

printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' \
  | docker exec -i mediacave-smoke bui-media-cave mcp --db /state/pilot.sqlite \
  | jq -e '[.result.tools[].name] | sort == ["movie_details","recommend_movies","search_movies"]'

python3 tests/import_playback.py http://127.0.0.1:8090 "$fixtures/film/T/Test Film (2020).mkv"

docker stats --no-stream --format 'Smoke container RAM {{.MemUsage}}' mediacave-smoke
docker exec mediacave-smoke awk '/^(Uid|Gid):/ { if ($2 != 10001 || $3 != 10001) exit 1 }' /proc/1/status
docker stop mediacave-smoke >/dev/null
mkdir -p "$fixtures/photo/Album" "$fixtures/serie"
sudo chgrp 65542 "$fixtures/photo"
chmod 750 "$fixtures/photo"
docker run -d --name mediacave-standalone --volumes-from mediacave-smoke \
  -p 127.0.0.1:18090:8090 \
  -v "$fixtures/photo:/photo:ro" -v "$fixtures/serie:/serie:ro" mediacave-release
base=http://192.168.8.26:8090
nas_curl() {
  curl --noproxy '*' --connect-to '192.168.8.26:8090:127.0.0.1:18090' -fsS "$@"
}
nas_curl --retry 10 --retry-all-errors --retry-delay 1 "$base/settings" -o /dev/null
docker exec mediacave-standalone awk '
  /^Uid:/ { if ($2 != 10001 || $3 != 10001) exit 1 }
  /^Gid:/ { if ($2 != 65542 || $3 != 65542) exit 1 }
  /^CapEff:/ { if ($2 !~ /^0+$/) exit 1 }
' /proc/1/status
nas_curl -H 'Content-Type: application/json' -d '{"source":"photo"}' \
  "$base/settings/api/browse_library_folders" | jq -e '.folders | any(.name == "Album")'
nas_curl -H 'Content-Type: application/json' -d '{}' \
  "$base/settings/api/get_library_settings" | jq -e '.sources | any(.source == "series" and .mount == "/serie")'
nas_curl "$base/msx/movies.json?all=true" | jq -e \
  '.items | any(.title == "Test Film" and .titleFooter == "Resume at 0:32")'
docker run --rm --user 10001:10001 mediacave-release --version
if docker run --rm -e PGID=0 mediacave-release --version; then
  exit 1
fi
docker stop mediacave-standalone >/dev/null
docker run --rm --entrypoint sh mediacave-release -c '! command -v python3'
docker build -t mediacave-tests - <<'EOF'
FROM mediacave-release
USER root
RUN apk add --no-cache python3 nodejs
USER 10001:10001
EOF
git show 77a8cbc7ee9c084314302a555852b208f409d2d1:src/import_films.py > "$fixtures/legacy-import.py"
for suite in library_import importer_parity movie_browsing; do
  docker run --rm --entrypoint python3 \
    -e MEDIACAVE_TEST_REFERENCE=/tmp/legacy-import.py \
    --mount "type=bind,src=$fixtures/legacy-import.py,dst=/tmp/legacy-import.py,readonly" \
    --mount "type=bind,src=$PWD/tests,dst=/tests,readonly" \
    --mount "type=bind,src=$fixtures/media,dst=/media,readonly" \
    --mount "type=bind,src=$PWD/examples/pilot.json,dst=/config/pilot.json,readonly" \
    mediacave-tests "/tests/$suite.py" /usr/local/bin/bui-media-cave /media /config/pilot.json
done

mkdir -p dist/package/examples
docker cp mediacave-smoke:/usr/local/libexec/bui-media-cave dist/package/bui-media-cave
python3 tests/series_playback.py dist/package/bui-media-cave "$fixtures/media"
headers="$(readelf -l dist/package/bui-media-cave)"
[[ "$headers" != *INTERP* ]]
