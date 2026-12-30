exec 2>&1
[ "$RUNNER_OS" = macOS ] && osascript -e 'set volume output volume 100 without output muted'
export RUST_LOG=debug
./target/debug/examples/tmp_play tmp-probe/beeps.mp4
echo "== recorded"
./target/debug/examples/tmp_record 9 c rec.mp4 & sleep 2
./target/debug/examples/tmp_play tmp-probe/beeps.mp4; wait
[ -f rec.mp4 ] && echo "VID rec $(base64 < rec.mp4 | tr -d '\r\n')"
if [ "$RUNNER_OS" = macOS ]; then
  T=$(find target/debug/deps -name 'play-*' -perm +111 -type f | head -1)
else T=$(ls target/debug/deps/play-*.exe | head -1); fi
echo "== play tests with speakers"; (cd crates/pixelpouch-play && "../../$T" --test-threads 1)
true
