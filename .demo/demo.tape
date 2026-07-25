# Demo GIF for the README. Build with: vhs .demo/demo.tape
# Shows the one thing that matters: a workflow every static linter passes,
# and the three things only a live check can catch.
#
# Width is sized so the longest finding (157 chars) never wraps; height fits
# the whole story without the opening line scrolling away.

Output docs/demo.gif

Set FontSize 16
Set Width 1620
Set Height 610
Set Padding 22
Set TypingSpeed 45ms

# Set up off-camera: demo workspace + the real binary on PATH.
Hide
Type "cd ~/Desktop/wontfly/.demo && export PATH=$HOME/Desktop/wontfly/target/release-dist:$PATH && clear"
Enter
Sleep 1s
Show

Type "# valid YAML. every static linter passes it. so why does CI keep dying?"
Enter
Sleep 2500ms

Type "cat .github/workflows/deploy.yml"
Enter
Sleep 4s

Type "wontfly"
Enter
Sleep 5s

Type "# three real bugs, caught in 3s — before the push, not 90s into CI."
Enter
Sleep 3500ms
