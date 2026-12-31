#!/bin/bash
# Starts the packed Latent.app like a user would, and looks at what it does.
#
# Usage: tools/check-mac.sh   (after tools/package-mac.sh, with some photos in samples/)
# Pictures of the window are in out/check afterwards. Quits any other Latent.
set -euo pipefail
cd "$(dirname "$0")/.."
check="$PWD/out/check"
rm -rf "$check"
mkdir -p "$check/unpacked" "$check/photos"
# Editing writes next to photos, so only copies.
cp samples/* "$check/photos/"
photos=("$check"/photos/*)
settings="$HOME/Library/Application Support/Latent/preferences.json"

# What the tester gets is the zip.
ditto -x -k out/Latent-*-mac.zip "$check/unpacked"
app=$(echo "$check"/unpacked/*/Latent.app)
codesign --verify --strict "$app"
# "rejected" is expected without a paid account. "Damaged" would be worse: nobody could open that.
spctl --assess --verbose=2 "$app" || true
program="$app/Contents/MacOS/latent"
file "$program"

wait_for() { # SECONDS WHAT COMMAND...
    local seconds=$1 what=$2
    shift 2
    for _ in $(seq "$seconds"); do
        if "$@"; then echo "fine: $what"; return; fi
        sleep 1
    done
    echo "FAILED: $what" >&2
    ps aux | grep -i latent >&2 || true
    cat "$HOME/Library/Application Support/Latent/crash.txt" >&2 || true
    exit 1
}
gone() { ! pgrep -x latent >/dev/null; }
settled() { [ -s "$1" ]; }

for photo in "${photos[@]}"; do
    name=$(basename "$photo")
    "$program" "$photo" --screenshot "$check/$name.png" &
    wait_for 90 "a picture of $name" settled "$check/$name.png"
    wait_for 20 "it quits by itself" gone
done
arch -x86_64 "$program" "${photos[0]}" --screenshot "$check/intel.png" &&
    echo "fine: the Intel version" || echo "not checked: the Intel version"

# From the Finder: the program gets the photo as an event instead of an argument.
open -a "$app" "${photos[0]}" --args --screenshot "$check/finder.png"
wait_for 90 "a photo opened in the Finder" settled "$check/finder.png"
wait_for 20 "it quits by itself" gone

# And while it runs already.
rm -f "$settings"
mkdir -p "$check/other"
cp "${photos[1]}" "$check/other/"
open -a "$app"
wait_for 30 "it starts" pgrep -x latent
sleep 5
open -a "$app" "$check/other/$(basename "${photos[1]}")"
sleep 8
screencapture -x "$check/screen.png" || true
[ "$(pgrep -x latent | wc -l)" -eq 1 ] || { echo "FAILED: it runs twice" >&2; exit 1; }
ps -o rss=,command= -p "$(pgrep -x latent)"
osascript -e 'tell application id "app.latent.Latent" to quit'
wait_for 20 "it quits when asked to" gone
grep -q '/other' "$settings" || { echo "FAILED: the second photo wasn't opened" >&2; cat "$settings"; exit 1; }
echo "fine: a photo opened while it runs"
rm -rf "$check/unpacked" "$check/photos" "$check/other"
