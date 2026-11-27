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
  docker rm -fv mediacave-smoke >/dev/null 2>&1 || true
  rm -rf "$fixtures"
}
trap cleanup EXIT
sh examples/make-pilot-media.sh "$fixtures/media"
mkdir -p "$fixtures/film/T"
cp "$fixtures/media/two-tracks.mkv" "$fixtures/film/T/Test Film (2020).mkv"
for lang in da vi es; do
  cp "$fixtures/media/sample.en.srt" "$fixtures/film/T/Test Film (2020).$lang.srt"
done
docker run -d --name mediacave-smoke \
  -p 127.0.0.1:8090:8090 \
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
docker run --rm --entrypoint sh mediacave-release -c '! command -v python3'
docker build -t mediacave-tests - <<'EOF'
FROM mediacave-release
USER root
RUN apk add --no-cache python3 nodejs
USER 10001:10001
EOF
git show 77a8cbc7ee9c084314302a555852b208f409d2d1:src/import_films.py > "$fixtures/legacy-import.py"
for suite in library_import importer_parity; do
  docker run --rm --entrypoint python3 \
    -e MEDIACAVE_TEST_REFERENCE=/tmp/legacy-import.py \
    --mount "type=bind,src=$fixtures/legacy-import.py,dst=/tmp/legacy-import.py,readonly" \
    --mount "type=bind,src=$PWD/tests,dst=/tests,readonly" \
    --mount "type=bind,src=$fixtures/media,dst=/media,readonly" \
    --mount "type=bind,src=$PWD/examples/pilot.json,dst=/config/pilot.json,readonly" \
    mediacave-tests "/tests/$suite.py" /usr/local/bin/bui-media-cave /media /config/pilot.json
done

mkdir -p dist/package/examples
docker cp mediacave-smoke:/usr/local/bin/bui-media-cave dist/package/bui-media-cave
python3 tests/series_playback.py dist/package/bui-media-cave "$fixtures/media"
headers="$(readelf -l dist/package/bui-media-cave)"
[[ "$headers" != *INTERP* ]]
