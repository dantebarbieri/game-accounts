# Rage fixtures

`bots.json` and `calibration.json` are `bots.json` and `calibration/standard.json` from
[rage-game](https://github.com/dantebarbieri/rage-game) at `3b984c29ded28f0741c31a496b40c237db13fae7`.

`requests.json` holds what `rage-server` at that commit sent to accounts in five games, recorded
from the fake accounts service in its own tests. IDs and times are placeholders, the length is
set to 15 minutes because the recorded games took under a second, and repeated turn updates are
left out.
