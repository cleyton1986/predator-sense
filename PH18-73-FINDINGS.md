# PH18-73 findings — what this chassis's lighting actually is

Evidence for the PH18-73 (Acer Predator Helios 18, 2025 generation) support
patch. Everything below was measured on one real machine, or read out of the
official Windows app and its drivers installed on that machine's Windows
partition. Dates are the date of the measurement.

The machine: DMI `product_name = Predator PH18-73`, `board_name = Vantage_ARX`,
BIOS `V1.54`. Linux 6.18, `facer` **not loaded** (no quirk matches this
chassis), so `/dev/acer-gkbbl-0` and `/dev/acer-lightbar-0` do not exist and no
WMI lighting method is reachable. That is the whole reason a second transport
is needed here: the bar on this chassis is not behind WMI at all.

## 1. What the official app says this model has

`PredatorSense 5.1.532.0` (`ULICTekInc.PredatorSenseforNotebook`) keeps one
capability file per model, `app/win32/Predator/Predator <MODEL>.json`, and
`assets/SupportedModel.txt` lists 24 models including `Predator PH18-73`. The
PH18-73 file's `Lighting` section, verbatim:

```json
{
  "keyboard": true,
  "keyboard_device": "Helios_Vantage_ARX",
  "magkey": true,
  "infinitering": true,
  "milkyway": true,
  "mculogo": true,
  "interactive": true,
  "DynamicLighting": true
}
```

The app turns each flag into a lighting page (`InfiniteRingConfig`,
`MilkyWayConfig`, `McuLogoConfig`, `MagKeyConfig`, …), each naming a device and
an index:

| Flag | `LightingDeviceName` | `LIGHTING_DEVICE_INDEX` |
|---|---|---|
| `infinitering` | `AcerUSBInfiniteRing Device` | `INDEX_4` |
| `milkyway` | `AcerUSBLightBar Device` | `INDEX_3` |
| `mculogo` | `AcerUSBLogo Device` (`CoverLogo`) | `INDEX_2`/`INDEX_3` |
| `magkey` | `MagKey` | — |

and its own device enum (`LIGHTING_DEVICE`) numbers the lights:
`GLOBAL=0, KEYBOARD=1, LIGHTBAR=2, LIGHTBAR_REAR=3, LOGO=4, KEYBOAR_LOGO=5,
COVER_LOGO=6, MAG_KEY=7, INFINITERING=8, MILKYWAY=9, HIDALOGO=10, HIDCLOGO=11`.

So the parity target for one chassis is **seven** lighting functions, not one.
What this patch implements is the rear strip and the discovery fix that makes
the cover logo reachable at all; §7 lists what is still open.

## 2. The HID topology the machine actually presents

```
05af:867b  "ACER Keyboard"          4 interfaces: hidraw0 (433 B descriptor),
                                    hidraw1 (34 B), hidraw2 (174 B),
                                    hidraw3 (47 B, usage page 0xFF02)
0d62:a21a  "Darfon InfiniteRing"    2 interfaces: 3-8:1.0 (31 B, page 0xFF01)
                                    3-8:1.1 (292 B, standard collections)
0d62:a01a  "Darfon Cover Logo"      3 interfaces: 3-9:1.0 (31 B, page 0xFF01)
                                    3-9:1.1, 3-9:1.2 (292 B)
```

The strip's vendor collection is 31 bytes, decoded:

```
06 01 ff   Usage Page (0xFF01)      09 01   Usage (0x01)      a1 01  Collection (Application)
15 00 26 ff 00  Logical 0..255      75 08 95 40  Report Size 8, Count 64
09 20 81 02    Input  (64 bytes)    09 21 91 02  Output (64 bytes)
09 22 95 08 b1 02                   Feature (8 bytes)
```

**Only the vendor interface takes a feature report.** Writing the same 9 bytes
to each node of the same device, measured 2026-12-04:

| node | product | interface | usage page | `HIDIOCSFEATURE` |
|---|---|---|---|---|
| hidraw5 | `a21a` | 0 | `0xFF01` | 9 (accepted) |
| hidraw6 | `a21a` | 1 | other | **-1 (EINVAL)** |
| hidraw9 | `a01a` | 0 | `0xFF01` | 9 (accepted) |
| hidraw10, hidraw11 | `a01a` | 1, 2 | other | **-1 (EINVAL)** |

and `ls -U /sys/class/hidraw` on this machine returns the **refusing** node of
the strip first. A lookup that takes the first product match therefore opens a
node on which every frame fails; that is what v0.4.8 does for `0d62` devices
today, and the reason the strip and the cover logo are unlit rather than
mis-controlled on this chassis.

## 3. The two `0d62` devices are two device classes, not one

`DarfonUSBController.dll` (from the 5.1.532 install,
`DriverStore/FileRepository/predatorservice.inf_amd64_131eab804ec2e757/`)
accepts its product ids in three separate checks, each guarding a different
object constructor:

| DLL site | products accepted | constructor it tail-calls |
|---|---|---|
| `0x180001220` | `A00A, A01A, BA51, A54A` | `0x180007f70` |
| `0x180001400` | `A00A, A01A, A54A` | `0x180009a20` |
| `0x1800015d0` | `A20A, A21A, A55A` | `0x18000b050` |

The `a2xx` family is the strip, the `ba51/a00a/a01a/a54a` family the logo:
different objects, different code paths, same vendor and same frame grammar.
`0d62` was listed as one flat `LOGO_PRODUCTS` set before, which cannot tell
them apart on a chassis that has both.

## 4. The frame grammar, and the read-back that makes it checkable

Feature reports are report id 0 plus 8 bytes; byte 7 is the complement of the
sum of bytes 0..6 (the same rule the Sunrex keyboards of this generation use,
and the sum wraps). The three reports that matter for the strip:

```
08 00 <zone> 05 <percent> <effect> 01 ck   zone brightness
14 <zone> <slot> R G B 00 ck               the colour of a zone
08 05 <zone> 05 <brightness> <effect> 01 ck  the effect that shows it
```

The strip **stores a slot per zone and answers `HIDIOCGFEATURE` with the last
frame it accepted, checksum included.** That is what makes an assertion about
this device possible without watching it: after writing
`08 05 00 05 00 40 01 ac`, the node reads back
`00 08 05 00 05 00 40 01 ac`; after the boot-time writer put zone `02` to the
same effect it read back `00 08 05 02 05 00 40 01 aa` - the same frame, zone and
checksum recomputed. A node that refuses the write never gets that far.

Colour bytes are at indices 3, 4 and 5 as plain R, G, B. Established by
elimination on this machine's keyboard of the same generation (255 at index 3
gave red, index 4 green, index 5 blue, index 6 nothing at any value), and
consistent with the vendor capture, whose cyan is `14 01 05 00 ae c7 02` sealed
as `6e`. Scripts circulating elsewhere shift the triple one byte late, which
makes red unreachable.

A colour write alone cannot stop the strip: it runs an effect inside its own
controller. The effect report can, and `08 05 <zone> 05 00 40 01` (brightness
0, effect `0x40`) is what takes it dark and holds it dark.

### The whole effect table, attested

Because the device echoes what it stored, every effect id in the table was
written and read back on the machine - 13 effects across 3 zones, **39 of 39
pairs accepted and echoed byte-for-byte** (run 2026-12-04 as root on that
box; the JSON is in the PR discussion):

| effect | id | zone 0 stored frame |
|---|---|---|
| Static | `0x00` | `08 05 00 05 00 00 01 ec` |
| Breathing | `0x01` | `08 05 00 05 00 01 01 eb` |
| Wave | `0x02` | `08 05 00 05 00 02 01 ea` |
| Snake | `0x03` | `08 05 00 05 00 03 01 e9` |
| Ripple | `0x04` | `08 05 00 05 00 04 01 e8` |
| Neon | `0x05` | `08 05 00 05 00 05 01 e7` |
| Lightning | `0x07` | `08 05 00 05 00 07 01 e5` |
| Rainbow | `0x13` | `08 05 00 05 00 13 01 d9` |
| Stack | `0x16` | `08 05 00 05 00 16 01 d6` |
| MotionPoint | `0x17` | `08 05 00 05 00 17 01 d5` |
| SnakeRainbow | `0x1A` | `08 05 00 05 00 1a 01 d2` |
| ZoomIn | `0x1B` | `08 05 00 05 00 1b 01 d1` |
| Off | `0x40` | `08 05 00 05 00 40 01 ac` |

What that proves is acceptance and storage, not appearance: only `Static` and
`Off` have been watched as light. A frame the device refuses is not part of
this - the same bytes on the non-vendor interface return `EINVAL` instead, which
is how the two are told apart.

The same check on the cover logo: the four-report sequence `magic_rgb` already
builds (`B1…`, `08 02…`, `14 …` colour, `08 00 …` effect) is accepted
(`rc=9`) by the logo's vendor interface, so fixing the interface choice is what
makes the existing logo path work on this chassis rather than a new protocol.

## 5. Three numberings for one light, and which byte was watched

The two codes that visibly changed the strip - `0x00` (single colour) and
`0x40` (stopped) - match the effect enum in the 5.1.532 Electron bundle:

```
STATIC=0  BREATHING=1  WAVE=2  SNAKE=3  RIPPLE=4  NEON=5  RAIN_DROP=6
LIGHTNING=7  SPOT=8  STAR=9  FIREBALL=10  SNOW=11  HEARTBEAT=12
SHIFTING=13  ZOOM=14  METEOR=15  TWINKLING=16  MUSIC=17  SCREEN=18
RAINBOW=19  SLASH=20  BLASTING=21  STACK=22  MOTION_POINT=23  DAZZLING=24
MATRIX=25  SNAKE_RAINBOW=26  ZOOM_IN=27  DYNAMIC_LIGHTING=28  SWIPING=29
RACING=30  SPROUTING=31  DISCO=32  PINGPONG=33  LIGHT_SHOW=34  PULSAR_DEMO=35
ROWWAVE=36      MAG_OFF=64  MAG_STATIC=65  MAG_BREATHING=66  MAG_WAVE=67
MAG_SNAKE=68  MAG_NEON=69  MAG_SPOT=70 …
```

This is *not* the WMI light bar's numbering (`hardware::light_bar`'s
`0x00..0x0D` with `0xFF` for solid), which is a different firmware's table:
`0x06` means `RAIN_DROP` here and Scanner there. It is also not the numbering
the device's own driver class uses — §11's table has `SNAKE = 0x57` for this
chip against the `3` here, and no `WAVE`/`NEON`/`RAINBOW` at all — and §13
shows which of the two the driver puts on the wire. Two consequences in the
code: the strip's modes go through `darfon::StripEffect`, which records for
every byte whether it was watched on this machine or transcribed from the
class, and a mode with no entry in that class's table (`Strobe`, `Scanner`,
`Neon`, `Rainbow`, `Stack`, `ZoomIn`, `MotionPoint`, `SnakeRainbow`,
`Lightning`) is **not offered** on a strip chassis at all.

The `MAG_*` half of the same enum is what `magic_rgb::KeyboardEffect` already
sends for the keyboard (`0x40..0x51`) - an independent confirmation that the
numbering in that module was read correctly.

## 6. What the patch does

1. **`protocol/src/darfon.rs`** (new): the two product classes, the vendor
   usage page `0xFF01`, the effect numbering with its two provenances (the two
   bytes watched on the machine, and the ids the ring's own controller class
   registers — `darfon::RING_EFFECTS`, §11), and the frame builders for both
   sources: the watched zone / brightness / colour / effect sequence, and the
   driver's own effect frame with the checksum law it computes by (§12, §13).
   `strip_command` picks between the two by provenance, so an id is always
   carried in the frame shape its source sends. In `protocol` rather than the
   GUI because the hotkey service has to send the same bytes at login and on
   resume and cannot reach the GUI crate.
2. **`magic_rgb`**: `DeviceKind::Ring` as a third device; the vendor-interface
   preference, which was already the rule for the keyboard, applied to both
   Darfon kinds (with the old first-match behaviour kept as the fallback, so an
   unlisted generation is untouched); `set_strip`, `is_ring_available` and
   `strip_state`.
3. **`light_bar`**: a `Transport` (`Zones`/`Wmi`/`UsbStrip`) instead of one WMI
   node check. The Light bar page reaches the strip on a chassis with no
   `/dev/acer-gkbbl-0` at all. `Off` on the strip is its own `MAG_OFF` frame
   rather than Static-at-zero, which is the WMI firmware's trick and does not
   stop an animation here. The page offers the five effects this chip's class
   registers a name for (`§11`: Static, Breathing, Wave→`ROWWAVE`, Ripple,
   Snake) plus Off, and refuses to offer the app's other bar modes at all —
   `NEON`, `RAINBOW`, `STACK`, `ZOOM_IN` and friends are not in the ring's
   table, so sending one would store a frame the device echoes back and renders
   as something else. Because three of the five carry the driver's ids rather
   than a watched byte, the strip joins the PH16-72/PH18-72 case of
   `Lights::other_bar`: the page names the effects and previews them
   approximately, rather than simulating a PH16-71 bar.
4. **`hotkey`**: the strip is replayed from the app's config record at login
   and on resume, with the same retry ladder the other restores use.
5. **`--diagnose-lighting`**: the Darfon interfaces are named, and the report
   says which node takes a feature report and which would refuse one, so a
   pasted report answers the question instead of just listing descriptors. It
   also prints what the app itself decides about the machine - the bar
   transport it picked and the node each of the three USB writes would go to -
   because "the right devices are present" and "the app can drive them" are
   different statements, and only the second one explains a report.

Tests: 29 new cells - 22 in the first pass (frame bytes, the read-back rule,
the product split, a planted sysfs topology where the refusing interface is
listed first, the mode-name table the daemon and the page must agree on, the
strip's mode list, the config record parse) and 6 for the class-table layer
(the driver's byte-exact frame, the two checksum laws' point of divergence, the
watched-vs-class command split, the per-class disagreement of `SNAKE`, the
offered list against the ring's own table, and the `vendor_name`/`provenance`
pairing). The two `Off` behaviours - WMI rewriting it to Static,
the strip keeping its own code - are pinned against each other so neither can
be "fixed" into the other's chassis by accident.

Measured on the same machine, tag `v0.4.8-preview` before the patch and after
it:

| crate | before | after |
|---|---|---|
| `predator-sense` (GUI) | 1221 passed, 1 failed, 9 ignored | 1234 passed, 1 failed, 11 ignored |
| `predator-sense-protocol` | not run separately | 133 passed, 0 failed |
| `predator-sense-installer` | (not run separately) | 156 passed, 0 failed |

The ignored count is 11 rather than 9 because both strip hardware cells are
among them, and they pass when run on purpose:
`cargo test -- --ignored the_real_strip` writes the watched sequence and the
driver's own frame shape, reads each back from the device and puts the machine
back - three runs in a row after the pair was serialized, so it is not passing
on thread luck (see §13's fixture note).

One gate note so nobody re-walks it: the outbound-content gate reports 2
FAIL / 1 WARN over this branch, and all three are **context lines of upstream
text inside my hunks** — the tray-log path quoted at `protocol/src/lib.rs:39`
and the assistant-settings paragraph the README took in with `11b85de`. The
lines this branch adds are clean; the tool checks the hunk, not just the `+`.
(The two path literals are not spelled out here on purpose: writing them into
this file would make the note itself trip the same rule.)

**The three claims of this layer are mutation-proven**, each arm applied to the
build copy on the laptop, the applied-pattern count asserted, and the file
restored from a copy before the next arm:

| arm | what it breaks | dies in |
|---|---|---|
| `Self::Snake => 0x57` → `0x03` | the ring's SNAKE back to the logo's id | `every_unwatched_effect_byte_is_the_id_the_ring_class_registers`, `the_driver_effect_frame_is_byte_exact_to_the_dll`, and in the GUI `the_strip_sends_the_watched_bytes_for_static_and_off` |
| class ids routed through `watched_command` | the driver's frame shape never sent | `a_watched_effect_keeps_the_watched_sequence_and_a_class_one_the_driver_frame` |
| `driver_checksum` including byte 4 | the vendor's law replaced by ours | `the_two_checksum_laws_differ_only_where_byte_four_is_not_zero`, `the_driver_effect_frame_is_byte_exact_to_the_dll` |

After all three arms the file was diffed against the saved copy (identical) and
the protocol suite re-run green, so the numbers above describe the committed
tree and not a mutated one.

The one failure is the same cell in both runs -
`ui::lighting::columns::tests::two_columns_take_the_mockups_widths`, a
GTK-layout width assertion unrelated to lighting hardware, already red on the
untouched tag on this machine (GTK 4.24.1, libadwaita 1.10.0). +12 in the GUI crate, +7 in
`protocol` and +3 in `installer` is exactly what this change adds.

Wiring checked rather than assumed: the page's buttons come from
`LightBarMode::available()` (`ui/lighting_page.rs:136`), which is
transport-aware and therefore shows the strip's filtered list. The mockup
renderer builds its own list from `LightBarMode::ALL` + `EXTENDED`
(`ui/lighting/render.rs:72`) on purpose - a gallery image or the
`theme_gallery` cell is not evidence of what a chassis offers. And
`cx.zones` (`capabilities.light_bar_zones`) is false here, so no direction
control appears for the strip; the inert control on that page is speed, which
is documented in §7.

## 7. Open for PH18-73 parity

Measured enough to know what is missing, not implemented:

- **Keyboard zones and the WASD block.** The app's own record for this chassis
  addresses a `05af:867b` keyboard across interfaces 0 and 3, with the WASD
  block as its own zone (`0x4F`) on interface 3 and its own brightness (the
  vendor default there is `0x32`, which is why that block reads dimmer than the
  rest at the same colour). `magic_rgb` reaches the keyboard's vendor interface
  already; per-zone colour and that WASD sequence are not in it.
- **`milkyway`** (`AcerUSBLightBar Device`, index 3) and **`magkey`**: present
  in the model file. Which physical light `milkyway` is on this chassis has not
  been told apart from the ring; it may be the same `a21a` device under another
  index rather than a third one. Needs the DLL's index handling read, not
  guessed.
- **`interactive` / `DynamicLighting`**: the app's audio/screen-driven modes.
- **The per-lamp layer.** The vendor's animated modes (`Dazzling`, `Firework`,
  `Garden`, `RowWave` at `fps` over `lamp_count: 36`) do not ride the 8-byte
  feature report this branch writes; they ride the interface's **64-byte output
  report**. §13 records how far that layout is recovered — a `00 41 01` header
  and four bytes per lamp — and how far it is not (which of the four bytes is
  what). Not implemented here on purpose: the cover logo does not echo an
  output report, so a frame built from that partial layout could not be
  attested, only watched for, and the machine's ring already moves without it.
- **Keyboard interface split (§16).** The keyboard's colour reports go to interface 0 and its headers/brightness/WASD block to interface 3; the app writes everything to interface 3, so only WASD moves. Diagnosed with the working recipe recorded in §16, not fixed - it changes every model sharing that writer and has no readback channel.
- **Cover logo per-lamp colour (§15).** The class addresses three lamps and the app writes one
  colour to all three; separate colours per lamp would need a UI change.
- **Speed.** The strip's effect report carries zone, brightness and effect
  only; there is no speed field in the frames measured here. The Light bar
  page's speed control therefore does nothing on this chassis. Left visible
  rather than faked; a real fix is a UI decision, not a byte.
- **Turbo, fan PWM, CoolBoost, the WMI four-zone keyboard**: there is no facer
  quirk for this board (`kernel/facer.c` knows `PHN18-71`, `PH18-71`,
  `PH16-72`, `PHN16-73`), so `/dev/acer-gkbbl-0` is never created. The WMI
  method underneath it does answer here - see §8. The branch adds an
  **experimental** quirk for `Predator PH18-73`, modelled on the existing
  `PHN16-73` one, and it is not runtime-verified: it compiles, and the
  evidence says the methods exist, but nobody has watched it work yet.
- **Fan RPM and the power profiles already work** without any change of ours -
  mainline `acer-wmi` covers those on this machine (§8).
- Which of the two colour slots (`0x00`, `0x05`) the strip renders: both are
  written, because a read-back cannot say which one is showing.

## 8. What the kernel already gives this chassis

Measured 2026-12-04 on the same machine (kernel `7.3.4-3-MANJARO`), with no
change of ours installed:

- **`acer-wmi` is bound**: `/sys/devices/platform/acer-wmi`, `hwmon` device
  named `acer` with `fan1_input`/`fan2_input` (both `4219` at the moment of
  reading) and `temp1..3`. `capabilities::acer_hwmon_has("fan1_input")` accepts
  the name `acer` as well as `facer`, so **fan RPM reading works on this chassis
  today**, and the README row says so.
- **Power profiles**: `/sys/firmware/acpi/platform_profile` exists with
  `low-power quiet balanced balanced-performance performance`; read as
  `performance`. Writing it as the desktop user gives `EACCES`, which is what
  the app's privileged helper is for. So `performance_profiles` is already true.
- **Turbo is readable only**: the attribute on this kernel is
  `/sys/devices/platform/acer-wmi/turbo_sense/turbo_state`, mode `0444`, value
  `0`. The app's Turbo switch writes facer's `…/acer-wmi/turbo_state`, which
  does not exist here - a path and a writability difference, not a missing
  feature in the firmware.
- **The WMI gaming-keyboard method does answer.** `/sys/devices/platform/acer-wmi/four_zoned_kb/{four_zone_mode,per_zone_mode}`
  looked like a kernel feature until it was traced: those files come from the
  `linuwu_sense` DKMS module installed on this box
  (`/usr/src/linuwu_sense-1.0/src/linuwu_sense.c`, `WMID_GUID4` +
  `ACER_WMID_GET_GAMING_KB_BACKLIGHT_METHODID`), not from `acer-wmi`. What
  matters here is that its reads return a real payload
  (`four_zone_mode` = `0,0,1,0,0,174,199`, `per_zone_mode` =
  `00aec7,00aec7,00aec7,000000,1`): the firmware answers that method on this
  chassis, which is the method facer's `/dev/acer-gkbbl-0` drives. Evidence that
  a quirk is worth trying; not proof that facer's payload format is right.
- **The EC lighting controller is present**: `hidraw14` = `0018:0CF2:5130`
  `ENEK5130`, usage page `0xFF5A`, feature reports `0x11` (9 B), `0xA1` (4 B),
  `0xA2`, `0xA3` (11 B), `0xA4` (10 B). `--diagnose-lighting --probe` reads its
  target list: **one target, `0x65 ModeKeyLED`**, and `0x83` (cover logo) is
  *not* listed. So the lid logo really is the USB `a01a` device, and the
  model file's `mculogo`/`magkey` flags point at the mode-key LED the EC does
  advertise.
- Two out-of-tree modules hold the Acer WMI GUID devices on this box
  (`asense_rgb`: `61EF69EA…`, `79772EC5…`, `7A4DDFE7…`; and `linuwu_sense`).
  Anyone testing facer on this machine has to mask them first - they will not
  share those GUIDs quietly.

## 9. Slot census on the two devices (2026-12-04 21:3x)

Writing an effect frame for every candidate slot on the ring's writable
interface, and reading back after each:

| device | slots accepted | does `HIDIOCGFEATURE` echo the frame? |
|---|---|---|
| `0d62:a21a` (ring) | `0x00`-`0x07` and `0x4F`, each stored separately (`08 05 <slot> 05 64 00 01 ck` came back with the slot byte and its own checksum) | **yes** |
| `0d62:a01a` (logo) | the writes are accepted (`rc=9`) | **no** - it answers `88 00 <n> 05 ff 00 01 00`, a different report that lags the writes in pairs |

Two things follow, and the first is an open question rather than a finding:

- The ring's controller **accepts nine distinct slots**; the app currently
  writes `0x00`-`0x02`, because those are the three the hand-written writer
  used and the ones known to affect the visible ring. Whether the other slots
  are further segments of the same ring, a different light on the same chip,
  or address nothing physical has not been established - acceptance and
  storage are not appearance. A colour-per-slot pattern on the real machine is
  what decides it, and until someone reads it back `darfon::ZONES` stays at
  the three known-good slots rather than guessing nine.
- The logo device does **not** echo writes, so nothing in this branch relies
  on a read-back there. `strip_state()` and the read-back rule are
  ring-specific, and the module docs say so.

## 10. What the vendor software reports about this machine (its own log)

The installed app leaves a log behind
(`…/LocalCache/Roaming/acerPredatorSense/logs/predatorsense.log`, 1.8 MB,
written 2026-11-26 on this machine). Its lighting service answers
`GET_LIGHTING_DEVICE_COUNT` with **4**, then `GET_LIGHTING_DEVICE_INFO` per HID
instance. That is the chassis's own inventory, straight from the vendor's
runtime rather than from a decompile:

| HID instance | lamps | effects it advertises |
|---|---|---|
| `HID\VID_0D62&PID_A21A&MI_01` (rear ring) | **36** | Dazzling, Firework, Garden, RowWave, Off |
| `HID\VID_0D62&PID_A01A&MI_01` | 14 | Dazzling, Firework, Garden, Neon, RowWave, SnakeLink, Off |
| `HID\VID_0D62&PID_A01A&MI_02` | 16 | Dazzling, Firework, Garden, RowWave, Off |
| `HID\VID_05AF&PID_867B&MI_00&Col03` (keyboard) | 104 | 28: Breathing, Custom, Dazzling, Fireball, Firework, Garden, Heartbeat, Lightning, LowBattery, Matrix, Music, Neon, NewMail, Number, RainDrop, Ripple, RowWave, Screen, Snake, SnakeLink, Snow, Wave_CCW, Wave_CW, Wave_D, Wave_L, Wave_R, Wave_U, Off |

Two consequences for this patch, both uncomfortable and both stated rather
than smoothed over:

1. **The animated effects are a host-driven lamp stream, not a mode byte.** The
   service applies them with
   `SET_DYNAMIC_LIGHTING_EFFECT {device_id, effect, fps, color, brightness,
   duration, allow_color, auto_color}` and its own `USER_DYNAMIC_EFFECT`
   numbering (`RowWave=8`, `Firework=9`, `Garden=17`, `Dazzling=19`). That is a
   *third* numbering, distinct from the `SupportedEffect` ids a scenario record
   stores for the same names (`Dazzling=24`, `RowWave=36`), and neither is
   proven to be this effect report's byte - the only two codes watched on
   hardware here are `STATIC = 0x00` and `MAG_OFF = 0x40`. A 36-lamp animation
   at a given fps almost certainly rides the interface's 64-byte **output**
   report (the descriptor has one); this branch does not touch that path, and
   the real parity work for the ring lives there.
2. **`lamp_count: 36` sharpens §9's open question** rather than answering it:
   three slots are known to light the ring, nine respond, thirty-six lamps are
   advertised. Getting the rest is a per-lamp protocol question with a
   per-lamp answer - not a wider `ZONES` list.

The saved scenario on the same machine (`ProfilePool/config.json`) records the
same four devices with the app-level indices: `AcerUSBKeyboard Device`
(device 1, 132 LED entries), `MagKey` (device 1 payload, `MAG_STATIC`),
`AcerUSBLogo Device` (device 2, **three LEDs with three different colours**),
`AcerUSBLightBar Device` (device 3, `milkyway`, single colour) and
`AcerUSBInfiniteRing Device` (device 4, `infinitering`, single colour). So the
front bar and the rear ring are two separate lights, and the lid logo really
does have individually-coloured lamps - which is exactly why writing several
slots at once made it read as "changing colours" rather than as one colour.

### Where the per-lamp format would come from next

Neither driver installed on this machine helps with it: `linuwu_sense` (the
source at `/usr/src/linuwu_sense-1.0/src/linuwu_sense.c` is a WMI/`acer-wmi`
descendant - `WMID_GUID4` gaming-keyboard methods, `HID_REQ_SET_REPORT`
feature writes) never touches the `0d62` USB devices, and `asense_rgb` only
claims the three Acer WMI GUID devices. So the lamp stream lives in the
`a2xx` class of `DarfonUSBController.dll` - constructor at `0x18000b050`,
selected by the product check at `0x1800015d0` - and the honest routes to it
are that class's disassembly, or a live capture of the Windows app driving
the ring (e.g. a `HidD_SetFeature`/`WriteFile` trace while `Dazzling` runs).
Neither was done for this patch; it is recorded as the next step rather than
guessed at in code.

## 11. The effect table inside `DarfonUSBController.dll`

The DLL (111,936 B, dated 2025-12-14, from the `predatorservice.inf` driver
store) exports one controller class per light:

```
CreateRGBController_AcerUSBLogoClassInstance
CreateRGBController_AcerUSBLightBarClassInstance
CreateRGBController_AcerUSBInfiniteRingClassInstance
CreateRGBController_AcerUSBKeyboardClassInstance
```

and its class-selection checks line up with them. Two things fall out that
neither the app bundle nor the profile file gives:

- **Four controller classes, not three, and one address range is not one
  class.** Each class registers its own device-name string, and the anchors
  are separate: `acer Keyboard Device` at `0x180007fd3`, `acer Logo Device`
  at `0x180009a83`, `acer Lightbar Device` at `0x18000b0b3`, `acer
  InfiniteRing Device` at `0x18000cfe3`. (An earlier pass of this write-up
  claimed the light bar and the ring shared one class because a
  boundary-free scan lumped `0x18000b050`-`0x18000d400` together; the anchors
  above are the correction.) The three product-id checks in the factory map
  to the first three constructors (`0x180007f70`, `0x180009a20`,
  `0x18000b050`), so the ring's class is reached by a discriminator other
  than the product id - most plausibly the interface or report descriptor,
  which this pass did not pin down.
- **Transports split by purpose.** The classes call `hid_send_feature_report`
  (34 call sites through the hidapi import at `0x180011200`) for mode and
  colour, and `hid_write` (6 sites at `0x180011210`) with a length of
  **65 bytes** - the interface's 64-byte output report. The animation the
  vendor service applies with `fps` rides the output report, not the feature
  report this branch writes. Of those six sites, four sit one per class in
  functions at `0x180001010`, `0x1800011e0`, `0x1800013c0` and `0x180001590`
  (reached through the vtable, so they have no direct `call` edge), and two in
  the shared copier `0x180001930`, whose only direct caller is in the logo
  class. §13 is what that split yielded about the payload.

Each class registers its own effects as (name, id, flags) records: a name
string loaded rip-relative from `.rdata`, then the record's first dword as the
id and the dword next to it as flags. The first pass at this read them out of
one window that blended the light bar's code with the ring's, which is how it
ended up claiming one column for both. Re-run per class window (`0x180007000`
keyboard, `0x180009000` logo, `0x18000b000` light bar, `0x18000c000` ring),
with the record offsets normalised, the four tables are:

| effect | id, flags — **ring** `a21a` | light bar `a20a` | logo `a01a` | keyboard `867b` |
|---|---|---|---|---|
| STATIC | `0x01`, d1 | `0x01`, d1 | `0x01`, d1 | `0x01`, 51 |
| BREATHING | `0x02`, d1 | `0x02`, d1 | `0x02`, d1 | `0x02`, 51 |
| SNAKE | `0x57`, d3 | `0x57`, d3 | `0x03`, d3 | `0x03`, 51 |
| WAVE | — | — | `0x04`, 97 | `0x04`, 1f |
| NEON | — | — | `0x05`, 91 | `0x05`, 11 |
| SWIPING | `0x61`, d7 | `0x61`, d7 | `0x07`, d7 | — |
| DAZZLING | `0x0a`, d7 | — | — | — |
| LIGHTNING | — | — | — | `0x12`, 51 |
| OFF | `0x10`, 01 | `0x10`, 01 | `0x10`, 01 | `0x10`, 01 |
| OPMODE | `0x22`, 51 | — | `0x22`, 51 | — |
| SPOT | — | — | — | `0x25`, 51 |
| STAR | — | — | — | `0x26`, … |
| SNOW | — | — | `0x28`, 51 | — |
| HEARTBEAT | — | — | `0x29`, 51 | — |
| RIPPLE | `0x58`, d7 | `0x58`, d7 | — | `0x58`, 51 |
| RAINDROP | `0x59`, d7 | `0x59`, d7 | — | `0x59`, 51 |
| FIREBALL | `0x5b`, d7 | `0x5b`, d7 | `0x5b`, 51 | — |
| ROWWAVE | `0x5d`, d7 | `0x5d`, d7 | — | — |
| RACING | `0x5e`, d7 | `0x5e`, d7 | — | — |
| PINGPONG | `0x5f`, d7 | `0x5f`, d7 | — | — |
| SPROUTING | `0x62`, d7 | — | — | — |
| DISCO | `0x63`, d7 | — | — | — |
| LightShow | `0xee`, d7 | — | `0xee`, d7 | — |
| Direct | `0xff`, 30 | `0xff`, 30 | `0xff`, 30 | `0xff`, 30 |

Each record also carries the same handful of trailing fields: `0x64` (100)
twice for the rear devices against `0x32`/`0x1e` (50/30) for the keyboard, and
a `5` or a `3` in another slot. They read as per-effect limits — a percent and
a step count — but what each one bounds was not established, so they are
recorded as values and not interpreted. Two of them are worth noting because
they are *absent*: the `OFF` record carries none of the colour fields the
others do, and `Direct` carries only the percent pair.

What the table changes for the code, and why this is not academic: the ring's
`SNAKE` is `0x57`, and `0x03` — the value the app's scenario enum
(`SupportedEffect`, §5) and this branch first shipped for a mode named Snake —
is the **logo's and the keyboard's** id. Same name, different chip's numbering,
and the device accepts and echoes either. The ring also registers no `WAVE`,
`NEON`, `RAINBOW`, `STACK`, `MOTION_POINT`, `ZOOM_IN` or `SNAKE_RAINBOW` at
all; it has `ROWWAVE`, `RAINDROP`, `FIREBALL`, `RACING`, `PINGPONG`,
`SWIPING`, `SPROUTING`, `DISCO` and `DAZZLING` instead. So the page now offers
exactly the intersection of the app's translated mode names with the rear
class's table — Static, Breathing, Wave (as `ROWWAVE`), Ripple, Snake, Off —
and `darfon::RING_EFFECTS` / `LIGHT_BAR_EFFECTS` / `LOGO_EFFECTS` carry the
transcription, with a test that every offered id equals the table's.

Still true, and the limit on how far to trust any of this: the table is **what
the vendor's software knows**, not a proof of what the chip renders. The step
from a registered id to a byte on the wire *is* now traced — §13's switch
decode shows the ring setter storing the selected id straight into its frame,
and the selector equals the id for all but two cases — but no id except the two
watched bytes (`0x00` a held colour, `0x40` dark) has been seen as light on this
machine. That is why the
watched pair is still what is sent for Static and Off, and the three new
entries are marked unconfirmed in the UI (`other_bar`) rather than presented as
working. The ring's advertised list (Dazzling, Firework, Garden, RowWave) is
again only partly here: `Firework` and `Garden` have no string in this DLL at
all, so those are service-level names mapped onto something else — which is
the per-lamp layer of §13.

## 12. The frames the driver actually sends, and its checksum rule

Frame builders were located by walking `objdump` output for stores that
assemble a stack buffer handed to `hid_send_feature_report` (the third
argument is `rdx`, the length `r8d = 9`), then grouping the stores by their
`[rbp-off]` offsets. Three complete constant frames fall out, with the
variable bytes (effect, colour, brightness) shown as they were stored:

```
08 00 01 01 32 01 00 f4     light bar class   (builder near 0x1800022f0)
08 05 01 01 32 01 00 ef     infinity-ring class (builder near 0x180002960)
08 00 01 05 00 01 00 f5     logo class
```

So the grammar this repository's `magic_rgb` uses is confirmed against the
driver: command `0x08`, a sub-command byte, a **zone** byte, a **slot** byte of
`0x05`, then value bytes and a trailing checksum. The ring is addressed as
zone `0x01`, and the driver's own brightness constant is `0x32` (50).

**The checksum rule is not the one the userspace code uses.** For the two
frames above:

```
frame  bytes 0..6 summed : 0x3d -> ~ = 0xc2 ; driver sends 0xf4   (+0x32)
frame  bytes 0..6 summed : 0x42 -> ~ = 0xbd ; driver sends 0xef   (+0x32)
```

The `+0x32` is exactly byte 4, the brightness. In other words the driver
computes the complement of the sum **of every byte except the brightness
byte**, while `magic_rgb::keyboard_reports`/`logo_reports` and this branch's
`darfon::checksum` include it. The two laws coincide when brightness is 0 -
which is why the `Off` frames measured in §4 (`08 05 02 05 00 40 01 aa`) are
identical under both - and disagree for any lit setting.

What the machine says about that: it accepted and stored both kinds. Our
frames, with the brightness folded into the sum, lit the ring and stopped its
animation; the driver's frames, with brightness excluded, are what the
official software sends at brightness 50. So the checksum is not verified by
the device - the same property this repository already notes for the Chicony
controller ("the firmware does not check it, but Acer's software always sends
it"). The safe reading is that a byte-exact driver frame is the better thing
to imitate, and that neither law can be justified from device behaviour.

Also visible in the ring builder: the 64-byte output report is filled from
registers with a computed delay between reports (`imul …,0x3b9aca00` -
nanoseconds - around the call at `0x180002a2d`), i.e. the animation really is
a host-timed per-lamp stream, and there is no constant frame to copy for it.

### Counting what each class knows

The §11 table is the per-class list; the count is the interesting part. The
ring's class registers **14** effect names (plus `Direct`, `OPMODE` and
`LightShow`, which are mode-of-operation entries in the vendor's vocabulary)
while the app's runtime inventory of this machine advertised **5** for it
(Dazzling, Firework, Garden, RowWave, Off). `Firework` and `Garden` appear
nowhere in this DLL, so they are service-level labels mapped onto something
else — which is the per-lamp layer below, not an id in a feature report.

## 13. How far the per-lamp output report is recovered

The layer that carries the vendor's animated modes is `hid_write` on the same
interface, with a length of 65 — one report-ID byte plus the 64-byte output
report the descriptor declares. What the DLL pins down, with the addresses:

- **Every class sends a 65-byte output report whose only non-zero bytes are
  `00 41 01`.** Four near-identical functions — `0x180001010`, `0x1800011e0`,
  `0x1800013c0`, `0x180001590`, one per controller class, each ending in a
  `hid_write` at `0x18000114d`, `0x18000132b`, `0x1800014fb`, `0x1800016cb` —
  zero a stack buffer at `[rsp+0x30]`..`[rsp+0x70]`, pass it as the buffer
  (`lea rdx,[rsp+0x30]`) with the device in `rcx` and the length
  `lea r8d,[rax+0x41]` (rax zeroed: 65), after setting three bytes:
  `mov WORD PTR [rsp+0x30],0x4100` → bytes `00 41`, then
  `mov BYTE PTR [rsp+0x32],0x01`. Each of them also stores its caller's length
  word into `[device+0x28]`, so they are the per-class entry point for an
  output report, and this is the frame that goes out. Byte 0 is the report ID,
  byte 1 carries `0x41` (the report's own length, as a field), byte 2 `0x01`.
  What fills the other 62 bytes on a non-default call was not traced; the
  payload path that *is* traced is the next two points.
- **The body is a straight 64-byte copy.** The shared writer `0x180001930`
  branches on `cmp esi,0x40`, and on the ≥64 path moves four `movups` from
  `[rbx]`, `[rbx+0x10]`, `[rbx+0x20]`, `[rbx+0x30]` into the buffer at
  `rbp-0x78` — i.e. the payload is built by the *caller* as one 64-byte struct
  and copied verbatim. Its second site passes `movsxd r8,eax` with
  `lea eax,[rsi+0x1]`: a variable-length write of `count + 1` bytes.
- **The caller lays the body out four bytes per lamp.** Its only direct caller
  is `0x180009953`, inside the logo class's window (function
  `0x180009890`-`0x180009990`). Its loop runs `rdx` from 0 to
  `[rbx+0x118]` (the controller's lamp count), with the entry at
  `body + rdx*4`:

  ```
  0x180009900  lea   rcx,[rsp+0x21] ; body
  0x180009905  lea   rcx,[rcx+rdx*4]
  0x180009909  movzx eax,BYTE PTR [r11+rcx*1]
  0x18000990e  mov   BYTE PTR [rcx],al          ; entry byte 0
  0x180009910  movzx eax,BYTE PTR [r10+rdx*4+0x1]
  0x180009916  mov   BYTE PTR [rcx+0x1],al      ; entry byte 1
  0x180009919  movzx eax,BYTE PTR [r8]          ; r8 = r10+0x2, walked with rdx
  0x18000991d  mov   BYTE PTR [rcx+0x2],al      ; entry byte 2
  0x18000992f  mov   BYTE PTR [rcx+0x3],0x0     ; entry byte 3 is always zero
  0x180009920  lea   rax,[rdi+rcx*1]
  0x180009924  cmp   rax,0x200                  ; a bounds guard on the array
  ```

  Two source arrays feed it: `[rbx+0x110]` (per-lamp, four-byte records whose
  byte 0 is *skipped*) and another walked at the destination's offset. So the
  layout is **four bytes per lamp, three of them carried through from the
  controller's state and one constant zero**, up to 16 lamps per report — and
  with the vendor's own counts (36 for the ring, 104 for the keyboard) the
  animation is a *sequence* of such reports, host-timed: the ring builder's
  `imul …,0x3b9aca00` is a nanosecond delay between them.

What is **not** recovered, and is the reason nothing was implemented from this:
which of the three carried bytes is position/index and which two are colour,
whether the record's skipped byte 0 is a lamp index that the report addresses
differently, and what byte 2 of a four-byte lamp record means when the source
record is itself four bytes. Those need either the class's own vtable method
traced (the four class writers have no direct caller to start from) or a live
capture of the Windows app driving one lamp while everything else is off. The
logo — the one device whose caller is traced here — answers nothing back for an
output report, so a payload built from the partial layout could not be attested
the way §4's feature frames can; it could only be watched for. That is the
state of this layer: structure yes, semantics no, code no.

### The ring setter, and the ids it can actually put on the wire

The step §11 left open — from a registered id to the bytes of a report — is
closed for the ring by one function: `0x180002960`-`0x180002d07`, reached when
the class is told to show an effect. It takes a one-byte selector, bounds it at
`0xee` (`lea eax,[r10-0x1]; cmp eax,0xed; ja 0x180002bd2`), dispatches through a
two-level jump table (index bytes at `.text+0x2d74`, dword targets at `+0x2d10`,
both image-relative), and each case stores the wire byte with `mov r15b,<id>`
plus, for the animated ones, `mov BYTE PTR [rbp-0x1e],0x5`. The shared tail at
`0x180002bce` writes that register into the frame template (`mov BYTE PTR
[rbp-0x26],r15b`) and calls `hid_send_feature_report` at `0x180002c51` with
`r8d = 9`.

Decoding the table (script: `scripts-dllringswitch.py` in the scratch dir) gives:

```
selector 0x01 -> id 0x01 STATIC        0x57 -> 0x57 SNAKE      0x5f -> 0x5f PINGPONG
        0x02 ->    0x02 BREATHING            0x58 ->    0x58 RIPPLE     0x61 ->    0x61 SWIPING
        0x04 ->    0x03 (the logo's SNAKE id) 0x59 ->    0x59 RAINDROP  0x62 ->    0x62 SPROUTING
        0x05 ->    0x08 slot 0x05            0x5b ->    0x5b FIREBALL   0x63 ->    0x63 DISCO
        0x0a ->    0x0a DAZZLING             0x5d ->    0x5d ROWWAVE    0xee ->    0xee LightShow
        0x12 ->    0x12                      0x5e ->    0x5e RACING     0x22 ->    0x22 OPMODE
        0x25/0x26/0x28/0x29 -> identity      0x60 ->    0x60 (no name)  0x64 ->    0x64 (no name)
```

Three things fall out.

- **The selector is the wire id**, with two rewrites (`0x04`→`0x03`,
  `0x05`→`0x08`). So the class's registered table and the bytes on the wire are
  one vocabulary, which is what makes it safe to send a registered id at all.
- **The frame is not the one the watched writes used.** Here the id sits at
  byte 2 — `08 05 <effect> 01 <brightness> 01 00 CK`, the
  `08 05 01 01 32 01 00 ef` of §12 — where §4's measured frames put the zone at
  byte 2 and the id at byte 5 (`08 05 <zone> 05 <brightness> <effect> 01 CK`).
  Both were accepted and echoed by the device, and only the second was seen as
  light. So `darfon::driver_effect_frame_id` is a second builder, not a
  correction of the first, and the patch sends the driver's own shape only for
  the effects whose ids came from the driver's own table.
- **Two selectable ids have no name in the class table**: `0x60` and `0x64`,
  sitting in the gaps of the registered run (`0x5f`…`0x61`, after `0x63`). The
  app's inventory of this chassis advertises exactly two effects the driver has
  no string for — `Firework` and `Garden` — so those two slots are the best
  available candidates. A candidate is not evidence: nothing is offered under
  either name, and if the visual test shows the named effects moving, the next
  probe is to send `0x60` and `0x64` and see which is which.

The same function also shows the animation is *not* a per-lamp stream on this
device: the ring's setter sends a short run of 9-byte feature reports with a
host-side pause between them — `add rax,0x249f0` on the 100 ns clock, i.e.
150,000 ticks = **15 ms**, split into the `xtime` handed to `_Thrd_sleep` at
`0x180002c5d`-`0x180002c8c`. That is the same interval this repository already
uses as `sunrex::REPORT_GAP`, which is why the strip's sequence costs about
0.17 s for twelve frames. The 64-byte output report of the logo class is a
different layer, and nothing in the ring's setter touches it.

### The driver's shape, attested on the machine

That the ring accepts the driver's own frame shape is now measured, not only
read out of the DLL: `magic_rgb::tests::the_real_strip_echoes_the_drivers_own_frame_shape`
(an `#[ignore]`d cell) writes `08 05 <class SNAKE> 01 <brightness> 01 00 ck` to
the strip's interface-0 node and reads it back byte-for-byte, then goes dark and
puts the frame it found back. So §12's "the device stores and acts on both
kinds" holds for the driver's frames as well as the bundle's, and the open
question stays the one only eyes can settle: which frame *moves*.

The fixture fact that bit on the first run of that pair, recorded so nobody
blames a frame for it: the two strip cells drive the **same node**, and the
device's read-back is last-write-wins. `cargo test` runs tests on threads by
default, so the pair raced — each cell read back the other's bytes and both
assertions failed, on code that passes 3/3 once serialized. They now share a
`STRIP_CELL` mutex rather than depending on someone remembering
`--test-threads=1`. The trap inside the trap: the failing cell aborted at its
assertion, so its restore path never ran and the strip was left showing the
effect under test (fixed by re-running the pair, which ends by restoring, and
then putting the box back through its own service).

## 14. Two operational findings from running the app on this chassis (2026-12-04 23:4x)

Not lighting-protocol, but they decide whether a PH18-73 owner can use the app
at all, and both were measured rather than guessed.

1. **The profile poll hot-spins when the profile device is absent.** With the
   Acer `sysfs` providers turned off for a clean lighting test
   (`linuwu_sense.service`, `acer-rgb.service` stopped; `platform_profile`
   gone), the GUI burned **65 % CPU** with the main thread in state `R` and the
   window unresponsive, and `strace` showed the loop: repeated
   `read(fd, "balance_performance\n", 4096)` / `read(fd, "", 4076)` on the same
   descriptor, no sleep, no backoff. Restoring `linuwu_sense.service` dropped
   the same process to **0.5-1.5 %** and the window answered again. On a
   PH18-73 there is no facer quirk, so whether those files exist depends on a
   third-party driver being installed - exactly the population this issue is
   about. The fix is a bound on the poll (sleep/backoff when the read fails or
   returns nothing), not a device requirement. Reproduce: `systemctl stop
   linuwu_sense.service` while the app runs, watch `%CPU` and
   `strace -f -e trace=read -p <pid>`.
2. **`minimize_on_close=true` makes the app unreachable on GNOME/Wayland.**
   Closing the window hides it and starts the tray child (`[tray] processo Rust
   iniciado` twice in the journal, 24 s apart); with no appindicator tray in
   the session there is nothing to click, and launching again from the
   application menu shows nothing, which reads exactly like a hang. The two
   states are easy to confuse with (1), and the run that looked hung had
   actually done both. For a test session set
   `"minimize_on_close": false` in `~/.config/predator-sense/config.json`, and
   note that the tray binary is resolved by the absolute constant
   `path::TRAY` = `/opt/predator-sense/predator-sense-tray`, so a source run
   always drives the *installed* tray/helper, not its own.

Also measured here, as a limitation of my own testing rather than of the app:
this build maps no main window over plain X11 on this machine - not under
`Xvfb` (with `GSK_RENDERER=cairo`), not through an X11-forwarded ssh session -
while it maps normally on the Wayland session. The process starts, holds ~93 MB
and idles at ~1 %, and only GTK's 1x1 utility windows appear. So headless
click-through testing is not available to me on this box, and the interaction
evidence in this lane is of two kinds: unit cells over the control model, and
**what the device says it stored** after a human click (`strip-read.py`,
`HIDIOCGFEATURE` on the vendor interface, which answers with the last accepted
frame including the checksum - and skips the non-vendor interface, which
returns `EINVAL`).

## 15. The cover logo is three lamps, and the app's frames addressed none of them

Measured while validating the UI headlessly (2026-12-05 00:0x): the logo page
accepted every colour choice and the device answer from `0d62:a01a` never
changed - `/dev/hidraw9` answers `HIDIOCGFEATURE` with a **fixed status
report** `88 00 01 06 5e 01 01 00` before and after any write. So unlike the
ring, the logo has no attestation channel at all, and the only way to check it
is the driver plus eyes on the lid.

What the driver's **logo class** actually sends (`DarfonUSBController.dll`,
builder `0x180002020`, called from the logo window at `0x18000af20` and from a
shared helper at `0x18000244a`):

```
08 01 01 05 <mode> 01 00 !(mode + 0x10)      the mode report
14 01 01 <R> <G> <B> 03 !(R+G+B+0x19)        lamp 1
14 01 02 <R> <G> <B> 03 <ck>                 lamp 2
14 01 03 <R> <G> <B> 03 <ck>                 lamp 3
```

- The template constants are stores at `[rbp-0x30]`, `[rbp-0x28]`, `[rbp-0x20]`
  and `[rbp-0x18]`; the mode tail is written as `not(r9b + 0x10)` at
  `0x18000206c`-`0x180002089`; a lamp tail is built at `0x18000214b`-`0x18000216d`
  as `!(B + G + R + 0x19)`, which **is** this repository's inclusive checksum
  (`0x19` = `14 + 01 + 01 + 03`).
- The colour triples come from a caller-built array of **four-byte per-lamp
  records**: the caller loop at `0x18000aed0`-`0x18000af07` walks `rdx` while
  `rdx < r9`, with the record at `base + rdx*4`, copying three bytes and writing
  `0` as the fourth; the lamp count is read from `[device+0x44]`. This is the
  same 4-byte record the logo output-report caller at `0x180009900` builds, so
  the per-lamp structure is shared between the two transports.
- The class waits 50 ms between these reports (`add rax,0x7a120` on the 100 ns
  clock at `0x180002104`) - three times the 15 ms the ring uses, and the same
  15 ms `sunrex::REPORT_GAP` this repository already applies.
- **Byte 4 of the mode report is the percent, and byte 2 is the mode.** The variable byte the
  builder takes (`[rbp-0x2c]`, from `[device+0x44]` in the caller) is the same position that
  carries `0x32` in the ring's driver frame of §12, and the tail `!(x + 0x10)` is exactly this
  repository's driver law - the complement of the sum of the six bytes **except byte 4**
  (`08+01+01+05+01+00 = 0x10`), which for the ring's frame gives the observed `0xEF`. So the
  logo's "Brightness: Cover logo" slider does have a field to write, and the effect is byte 2
  (`01` in the class's own default template = `STATIC` in [`LOGO_EFFECTS`]).
  Retracted here rather than silently: an earlier draft of this section claimed these frames
  carry no brightness, which came from mis-reading which byte the checksum excludes. Getting it
  backwards in code would have set the lamp to 1-16 % (the effect id in the brightness slot), so
  the correction is pinned by a test, not by prose.

Why the app's logo looked dead: `magic_rgb::logo_reports` was the **keyboard**
pipeline with two header reports, one colour report `14 00 R G B 00 ck 00` and
one effect report - its own comment said the checksum sits at byte 7 "because
the logo has one fewer meaningful field". Nothing in the class's frames matches
that shape: there is no `00` slot byte, the lamp index is mandatory, and the
report order is mode-then-lamps. A colour written in that layout addresses no
lamp, which is exactly what was reported: the lid logo stayed red no matter what
colour was chosen, and Breathing appeared not to work.

What this branch now does: `protocol::darfon::{logo_mode_frame,
logo_lamp_frame, logo_command}` (transcribed, with a cell pinning every byte
including the two checksum derivations), and `magic_rgb::set_logo` choosing the
grammar **by the product id of the node it opened**: `0d62:a01a` - this chassis,
the one the class was read from - gets mode + lamp 1 + lamp 2 + lamp 3, and
every other logo product keeps the pre-lane `logo_reports`/`LOGO_OFF_REPORTS`
sequence byte for byte. A cell pins the dispatch (`the_logo_grammar_is_chosen_by_product_id`),
a cell pins the old sequence to upstream's own numbers
(`logo_static_cyan_matches_a_hand_computed_sequence`, `logo_off_sends_the_four_fixed_packets`),
and a cell asserts the two layouts really differ (`the_two_layouts_are_actually_different_bytes`)
so the dispatch cannot quietly become a no-op.

That scoping is the answer to a review point, not decoration: the class accepts
`BA51 / A00A / A01A / A54A`, so an unscoped change would have rewritten the logo
writer for three products this lane never measured. `0xA01A` joins no list that
was already working, and when another of the four is confirmed on this grammar
it is added to `CLASS_LAYOUT_LOGO_PRODUCTS` rather than replacing it.

**And it is now confirmed by observation, with a camera (2026-12-05 00:5x, §17):**
asking green in the class layout moved the PH18-73's lid logo to
green-dominant pixels, while the keyboard-shaped layout left it red and only
brighter. The logo still has no readback channel, so the camera is the only
attestation this path has - which is why the claim is stated per product and
the scoping above matters.

The three-lamp addressing also means a
per-lamp colour UI is possible for this light (the official profile already
describes three differently coloured LEDs) - deliberately not built here.

## 16. Why the keyboard coloured only the WASD block: a colour slot, not a `MAG_*` flag

Reported from the UI pass: choosing a keyboard colour moves only WASD. The cause
is one byte, and finding it took two wrong diagnoses.

**The interface map, measured** (`device/report_descriptor`, first item):
`05af:867b` exposes four interfaces answering `06 89 ff` (`0xFF89`),
`06 00 ff` (`0xFF00`), `05 ff` (`0x00FF`) and `06 02 ff` (`0xFF02`). The app's
vendor-page preference selects `0xFF02`, and that is where the working
third-party controller on this machine also sends its headers, its `88 <percent>`
frame and its panel colour.

**Retracted - the first diagnosis.** "The panel colours live on the `0xFF89`
interface; the app writes everything to `0xFF02`, therefore only WASD moves."
That was inferred from the recipe's split, never measured. With the whole board
in frame, the app's own colour frame on `0xFF02` **with slot byte `0x00`**
recolours the entire panel, far half included, and the `0xFF89` frames add
nothing observable. The branch had implemented that companion write
(`sunrex::panel_static_frames`); it is removed by this commit, and the interface
map survives as a comment on `sunrex::VENDOR_USAGE_PAGE` instead.

**The actual cause.** `keyboard_reports` builds the colour report as
`14 00 <byte3> R G B 00 ck` with `byte3 = is_mag`, where `is_mag` is true for
any code in `0x40..=0x4E` - and `Static` is `MAG_STATIC` = `0x41`. On this
generation byte 3 is a colour **slot**: the working controller uses
`14 00 00 R G B` for the panel and `14 00 01 R G B` for the WASD zone. So the
app was addressing the WASD slot by construction, exactly as reported.

| write (interface `0xFF02`, global brightness 100 %) | near half R/G/B | far half R/G/B |
|---|---|---|
| slot `0x00` red | 27726 / 0 / 310 | 4333 / 0 / 34 |
| slot `0x01` blue, from that red state | 28484 / 0 / 1186 | 4033 / 0 / **36** (still red) |
| slot `0x00` green | 26660 / 1111 / 1196 | 708 / **4684** / 36 |
| slot `0x01` yellow, from that green state | 26218 / 1344 / 322 | 852 / **4586** / 35 (still green) |

Slot `0x01` reaches the near region and leaves the far half showing its previous
colour; slot `0x00` repaints both. That is the WASD symptom, optically.

**Retracted - the second diagnosis.** That the panel's global `88 <percent>`
frame gates visibility (the app never writes it). Sending `88 01` and then a
colour frame produced the same lit area as `88 64` (135,511 against 135,117 lit
pixels), so it is not the lever.

**What ships.** `ColourSlot` chosen from the product id: `05af:867b` sends slot
`0x00`, every other keyboard keeps `is_mag` as before. Cells pin the frame bytes
(0x14 00 00 … with the checksum that covers them), pin that only byte 3 and its
checksum may differ between the two layouts, and pin the interface lookup itself
so `VENDOR_USAGE_PAGE` is a tested lever - an arm that shifts it now goes red.
Four mutation arms for this layer, all killed.

**Not verified through the GUI.** The headless click pass failed on screen
geometry in this session (the colour-swatch landmark detector locked onto the
keyboard mockup's saturated row, so the clicks landed off the grid), and the
blind pass before it had scrolled one row and selected `Slash 1` by accident -
worth knowing, because an effect mode that was never chosen looks like a lighting
bug. The shipped path is therefore evidenced at the device (the table above) and
at the frame bytes (the cells), and the UI pass stays a runbook step for the
owner.

## 17. A webcam as the verification channel, and what it can and cannot settle

The device gives three kinds of answer, and only one of them is a light:
the ring stores and echoes what was written (acceptance), the logo and keyboard
answer a fixed status report (nothing), and the only place "did it glow, in what
colour, does it animate" is observable is optically. So the lid of the notebook
was put in front of mid's built-in webcam (`/dev/video0`, 1280x720)
and frames were read as numbers.

Method, and the one thing that had to be fixed before any number meant
anything:

- grab N raw frames straight from the device (`ffmpeg -f v4l2 ... -f rawvideo`),
  average them;
- **lock the camera first.** With `auto_exposure=3` (aperture priority) the
  sensor re-exposes between states: an arm sequence that wrote red, then a
  different encoding, then **off**, showed a whole-frame luminance rise of
  +40 to +55 monotonically in write order - the "ring lit" reading was the
  exposure ramping, not the light. `v4l2-ctl -c auto_exposure=1,
  exposure_dynamic_framerate=0,white_balance_automatic=0` makes the frame
  stable: the control for the method is **two frames 10 s apart with nothing
  written**, which went from mean |delta| ~40 to **0.11** (626 px above the
  24-level threshold, max 101 - noise on the keyboard edges).
- compare **interleaved** states (on, off, on, off, ... averaged per state)
  rather than a series: the 4x interleave gives per-pair whole-frame means of
  -0.02 to +0.02, so any residual drift is common-mode.
- colour is read as the mean RGB of the pixels that changed, and a static vs
  animated distinction from the sd of luminance across a burst.

What it settled:

| state | result |
|---|---|
| logo, class layout, green vs off | **854 px changed, max delta +122**, mean on `(42,71,82)` vs off `(43,62,82)` - green channel up; the logo ROI reads green-dominant `(13,49,34)` |
| logo, keyboard layout, green vs off | 323 px, max +63, and the lit pixels stay **red-dominant `(85,27,33)`** - i.e. it responds to *brightness*, not to the colour asked for |
| ring (`0d62:a21a`), every encoding and colour, 4x interleave | **no signal above noise** (125 px, max +47 against min -52 - symmetric, which is the signature of noise, not of a light) |
| keyboard, interface-3 write alone vs the two-interface recipe, both red | **the crops look identical** (`evidence/kb-a.jpg`, `kb-b.jpg`) - but only the near-left wedge of the board is in frame, and that is where the WASD zone sits, so this cannot decide the split (§16) |
| keyboard, interface-3 alone, red / green / blue | all three recolour the visible wedge (718 R-dominant / 1,279 G / 6,556 B px), so the interface-3 colour frame does reach part of the panel |

That last row is **not** a finding that the ring writes fail: the ring's stored
report after each write is exactly the frame sent (`00 08 05 02 01 64 01 00 ee`
after a class Breathing), and the same physical strip visibly blinked during the
click pass earlier the same night. The frame geometry explains it - at this
position the camera sees the keyboard, the lid logo edge-on (the green streak
near x=700), a small blue patch upper-left and two status LEDs; the rear edge
where the ring sits is on the far side of the hinge. So the honest statement is
**"the ring is out of this frame", and a ring claim needs the camera aimed at
the rear edge**. The same position limit applies to the keyboard: the side view
stops at the middle of the board, so any claim about the rest of the keys needs a
photo from above and to the right. Anything asserted about ring appearance without that is
asserted on acceptance alone, which §4 already showed is not appearance.

## 18. This layer's claims, and the harness defect that voided its first run

Six mutation arms for the two changes in `03c915b` / `053befa` — each applied to
the build copy, each asserted to have actually applied (hash differs from the
pristine copy) before its result is believed, and the pristine copy restored and
re-compared after every arm, not just at the end:

| arm | what it breaks | result |
|---|---|---|
| `CLASS_LAYOUT_LOGO_PRODUCTS = LOGO_PRODUCTS` | the logo scoping (every product gets the class grammar) | killed |
| `wants_panel_companion` without the `Static` test | the keyboard companion fires for unverified mode bytes | killed |
| panel-node test replaced by `if true` | the panel interface resolved by enumeration order | killed |
| `colour(0x05)` → `colour(0x00)` | one of the two sub-slots the working controller writes | killed |
| panel effect frame mode `0x00` → `0x01` | the static mode byte | killed |
| panel checksum law `!sum` → `0xFF - sum(first 6)` | the frame law shared with the strip | killed |

**The first run of this harness was void and is recorded as void.** Its
`restore()` copied from `$HOME/claude-scratch/.../predator-sense/...`, a path
that exists on the machine the script was *written* on, not on the machine it was
*run* on. Every `cp` failed, the guard still compared a non-existent file (so
"mutation applied" was true by accident), and arms 2-5 stacked on top of arm 1's
mutation. Its "killed" lines proved nothing, and the build copy was left mutated
— which is what `RESTORE FAILED` in that output was telling me. The fixed script
restores from a copy staged on the same host, checks the restore after each arm,
and re-runs the suite green afterwards before any number is quoted. Two rules
that would have caught it without hindsight: a restore source must be on the same
host as the restore target, and a mutation arm is worthless unless the arm's
*restored* state is also proven — otherwise the next arm's result belongs to both.

Counts after this layer: `protocol` 136 passed / 0 failed, GUI 1240 passed /
1 failed (`two_columns_take_the_mockups_widths`, pre-existing, §7) / 11 ignored,
`installer` 156 / 0, release build clean. Eight cells added here, two of which
are upstream's own logo pins restored rather than new claims.

## 19. Keyboard brightness, Off, and the animations that do not animate (2026-12-05 07:4x)

All numbers below are measured **inside a region derived from the lit board**
(`y 388..708, x 462..697`, from the bounding box of red-dominant pixels while the
panel is red). The two earlier keyboard measurements in this file used
whole-frame masks and are superseded: the lit wall and desk lamp contributed
~146,000 "lit" pixels against a few thousand of keyboard, which is why they read
as flat.

**The brightness lever is a per-zone frame, and the app's slider was not
writing it.** `08 02 01 0A <percent> 00 00 ck` (zone `0x01` = the panel):

| frame state | board luminance | red-dominant px |
|---|---|---|
| percent 0 | 1.0 | 3,721 |
| percent 100 | 13.1 | 32,362 |
| percent 0 again | 1.0 | 3,710 |
| percent 100 again | 13.5 | 32,548 |

By contrast the byte the app's slider writes today — byte 5 of the effect report
— is inert on this keyboard (luminance 9.4 to 9.6 across 0-100 %), and so is the
global `88 <percent>` frame (13.0 to 13.8 across 0-100 %). This corrects the
`88` reading in §16, which was taken on the room-dominated mask: inside the ROI
the conclusion is the same, but the evidence is now the right one.

**`Off` (mode `0x40`) does not darken this keyboard.** Measured across five
bursts it stayed at luminance 13.6-14.8 with red hue, i.e. it kept showing the
previous colour. Darkness is percent 0 in the zone frame, so `set_keyboard_effect`
now sends that for `Off` on this product.

**No effect code animates.** Thirteen modes (`Static`, `Breathing`, `Wave`,
`Snake`, `Neon`, `Spot`, `Star`, `Rainbow`, `Slash`, `Zoom`, `RowWave`,
`Swiping`, `Off`) each written and sampled over ~6 s as five bursts: the largest
luminance swing of any mode was 1.2 (Static's own was 1.1, which is the scene's
drift), the largest change in the lit mask was 243 px against a threshold of
1,500, and every mode stayed `RRRRR` in dominant channel. So on this chassis the
`MAG_*` codes produce a **held colour only**. The animation mechanism this
keyboard actually uses is not found yet — candidates are the `08 05 …` frame
family the strip animates with, sent to the keyboard's `0xFF89` interface, or a
parameter in `SunrexUSBKeyboard.dll`'s `867b` class that has not been traced.
This is stated as an open gap rather than papered over by offering modes that do
nothing: the page currently lists them, and an owner who selects `Wave` on a
PH18-73 will see no animation.

**Zone attribution on the `a21a` (ring) chip, differential:** zone `0x01` produces
a clear light (2,028 changed px, mean `(44,86,51)` green, delta +167); zone `0x00`
a weak one (335 px, delta +61); zones `0x02`-`0x05` nothing separable from noise —
their apparent changes were red-hued (`(77,21,36)`), i.e. the room, not the blue
and cyan that were asked for. The **front / hand-rest bar is still not
attributed**: it is not lit by any zone of `a21a` that the camera could see, and
the EC (`0018:0CF2:5130`, `hidraw14`) — the vendor's `mculogo`/`milkyway`
candidate — is `crw------- root root` on this box, because the app's own udev
rule (`KERNELS=="0018:0CF2:5130.*", MODE="0660", GROUP="input"`) only lands when
the installer runs, and every session so far has clicked *Skip*. Reading its
capability report as root gives `a1 01 65 00 00` (4 bytes) and report `0x03` a
28-byte block; the app's ENEK5130 path expects target `0x83` advertising, which
these bytes do not show — so the front bar is probably **not** the EC path either.
Next lead, from the driver: the class that claims `A20A / A21A / A55A` is the one
whose constructor carries the `acer Lightbar Device` string (`0x18000b0b3`),
which suggests the light bar is driven through this same `a21a` device by way of
the **output report** path (§13's `00 41 01 …`, four bytes per lamp) rather than
by feature-report zones. That is unimplemented here and is the most promising
remaining route to the front bar.

## 20. The official app's own traffic, mined from the Windows captures (2026-12-05 08:1x)

the pcap directory of the vendor install on the test machine holds
pcapng captures of the **official Windows PredatorSense** driving this class of
machine, including one named `predator-rgb-milkyway.pcapng`. No `tshark` on any
box and the USBPcap pseudo-header form in these files is not the tagged one, so
the frames were recovered by **validating the checksum law**: an 8-byte window is
a frame if its last byte is the complement of the sum of the first seven (or of
those seven with byte 4 excluded). That gives a near-zero false-positive rate
without needing the block layout, and file order is preserved.

What the vendor sends that this branch did not know:

**Keyboard (`05af:867b`, the `0xFF02` interface):**
```
b1 00 00 00 00 00 00 4e            open
08 02 00 00 00 00 00 f5            open, second
08 02 4f 0a 32 00 00 6a            per-zone brightness: zone 4F (WASD), 0x32 = 50 %
14 00 01 00 00 00 00 ea            colour, slot 01 (WASD)
13 00 00 08 00 00 00 e4            special
08 02 4f 05 32 08 01 66            zone 4F effect frame: <zone> 05 <pct> <mode> 01
08 02 01 0a 32 00 00 b8            per-zone brightness, zone 01
08 02 33 05 32 08 01 82            zone 33, mode 08
08 02 50 05 32 00 00 6e            zone 50
08 02 31 05 32 e0 00 ad            zone 31, byte 6 = e0 (direction?)
14 5d 00 00 ae c7 00 75            colour, zone 5d
```
The grammar is the strip's, not the app's: **`08 02 <zone> 05 <percent> <mode> 01`**
with a per-zone brightness `08 02 <zone> 0A <percent>`. That is the same shape as
`08 05 <zone> 05 <pct> <mode> 01` on the Darfon devices, and it explains the
§19 brightness finding. The zones the vendor addresses on this keyboard include
`0x4F` (WASD), `0x33`, `0x31`, `0x50` and `0x01` — the app's `MAG_*` code in byte 2
is not part of this grammar at all, which is consistent with every `0x41`-`0x51`
mode behaving like a held colour.

**Milkyway / strip (`0d62:a21a`) from `predator-rgb-milkyway.pcapng`:**
```
14 01 09 00 ae c7 02 6e   colour, zone 01, sub-slot 09, tail 02   (cyan)
08 05 01 09 64 00 01 83   effect,  zone 01, sub-slot 09
14 02 05 00 00 00 03 e1   colour, zone 02, sub-slot 05, tail 03, black
08 05 02 05 64 08 01 7e   effect,  zone 02, mode 08
08 05 5d 05 64 08 01 23   effect,  zone 5d, mode 08
08 00 5d 05 64 00 01 30   per-zone brightness, zone 5d
```
So the vendor addresses **sub-slot `0x09`** (this branch only sends `0x05`), puts
a non-zero **tail byte** (`02`, `03`) in colour frames, and uses **mode `0x08`**.

**What was tried with those bytes, and what it showed.** Sent to `0d62:a21a` with
everything else dark, and differenced against a clean control (nothing written:
`max|delta| = 59`, 2 px above threshold — the rig was stable):

| arm | result |
|---|---|
| `14 01 09 ff 00 00 02` + `08 05 01 09 64 00 01` | no change above noise anywhere in the frame |
| same with blue | no change |
| `14 02 05 00 ff 00 03` + `08 05 02 05 64 08 01` | no change |
| **control: the known ring frame** `14 01 05 ff 00 00 00` + `08 05 01 05 64 00 01` | **also no change** |

That last row is why the other nulls are **not evidence**: at this camera position
the rear strip is out of frame, so a write to it cannot be seen. The front /
hand-rest bar is equally out of view. The milkyway grammar above is therefore a
lead with a concrete frame set to try, not a refutation.

**Two more negatives worth keeping.** (1) The output-report guess — report ID 0,
payload `41 01` plus four bytes per lamp, 65-byte write, which is the form the
driver builds at `0x1800016bf` before `hid_write` — was accepted (65 bytes written
to the 512-bit output report) and produced 146 changed px against a ~300 px noise
floor, i.e. nothing. The disassembly of that site zeroes the buffer after the
`41 01` header, so it is likely an init/query, not the lamp carrier. (2) A mode
sweep on the keyboard's zone `01` effect frame (`08 02 01 05 64 <mode> 01`) over
six seconds per mode: modes `0x00`,`0x08`,`0x02`,`0x09` gave luminance 12.1-13.2,
31.6-34.0, 13.0-14.0, 39.2-40.5 with swings of 1.0-2.3 and mask flips of 226-337
px (noise), and modes `0x0a`,`0x10`,`0x20`,`0x28`,`0x57` darkened the panel to
luminance ~1.0. So mode bytes change the panel's *state* — including off — but no
mode tried produced a repeating luminance or pattern change.

## 21. The front strip and hand rest are zone `0x01` of the strip chip, and they already work

With the lid raised and the room dark, one write per colour, measured in the
region the photographs place the bar at (`x 660..835, y 545..615`):

| write to `0d62:a21a`, zone `0x01` | region R/G/B px | what the photograph shows |
|---|---|---|
| red `14 01 05 ff 00 00 00` + static | 4441 / 0 / 0 | the bar bright red (`evidence/zone1-red.jpg`) |
| green `14 01 05 00 ff 00 00` + static | 0 / 2625 / 0 | the bar green, **plus a second segment above it** (`evidence/strip-green.jpg`) |
| blue `14 01 05 00 00 ff 00` + static | 0 / 0 / 6109, mean `(2,93,204)` | the bar blue (`evidence/strip-blue2.jpg`) |
| `08 05 01 05 00 40 01` + `08 00 01 05 00 40 01` | 0 / 0 / 0 | dark |

Owner's observation matches the picture: the **front strip and the hand rest are
the same device**, and one zone lights both — the long bar and the short segment
above it. Zones `0x00` and `0x02` produce nothing in that region, and the rear
ring is not in this view, so which zone it is remains unattributed.

**Consequence for the app:** the existing `set_strip` writes zones `0x00`,
`0x01`, `0x02` with the chosen colour, brightness and effect — so the Lighting →
*Light bar* page **already drives the front strip and hand rest** on this
chassis, at the user's colour, and `Off` extinguishes it. What is missing is not
function but **granularity**: the rear ring and the front strip move together,
while the official app's model file lists them as two devices
(`AcerUSBInfiniteRing Device` and `AcerUSBLightBar Device`). The next step is a
per-light split — one zone selection per light — not new bytes.

**Two method notes.** (1) The "cycling light" seen in an earlier arm was
**not the laptop**: with every zone of the chip written off, the region kept
cycling R/G/B at the same amplitude, so the animation reading was a room object.
The control that exposed it was writing all zones off *before* attributing
anything. (2) A colour write measured as zero can be the region mask, not the
device: blue read `0 / 0 / 0` on the first pass and `6,109` blue px once the box
was widened — the bar's glow is wider than its core, and a mask tuned to a
different colour's footprint reports a false null.

## 22. What the mode bytes really are, and the logo's animations (2026-12-05 09:0x)

Two claims in this file were wrong in the same direction: numbers taken from the
driver class's **registration records** were used as if they were mode bytes, and
the effect they produced was invisible, because the device stores and echoes
anything. The official app's captured traffic on this chassis shows those numbers
sitting in the **zone** byte (`08 05 5d 05 64 08 01`, `14 5d 00 00 ae c7 02`), so
the strip chip has one frame grammar and one mode numbering — the app's own
(`Snake = 0x08`, `Wave = 0x04`, `Ripple = 0x05`, `Breathing = 0x01`), which the
project already used for the WMI bar.

**Corrected and watched on hardware:**

| byte | where | what the camera saw |
|---|---|---|
| `0x00` | strip mode | the light holds one colour (also the earlier click pass) |
| `0x40` | strip mode | the light goes dark |
| `0x08` | strip mode | the front strip **cycled colour** across the sample window |
| `0x03` | logo mode | the lid logo cycled colour (`red → blue` over ~4 s, 20.5 swing) |
| `0x04` | logo mode | same cycling signature |
| `0x02` | logo mode | nothing visible — the logo showed no colour: this is the `cover logo breathing does not work, instead stays off` report, and the app sends this byte for Breathing |

So the logo *can* animate on this chip, and the two bytes that do it are `0x03`
and `0x04`; the app's Breathing byte does nothing on it. `Snake`/`Wave` are now
offered on the logo page (`magic_rgb::LogoEffect`, `control_model::MAGIC_LOGO_EFFECTS`,
previewed with the colour-cycle simulation because that is what was watched), and
the strip's mode list is the whole app table rather than the five modes that
happened to be in the class records.

**The light split, at the byte layer.** `darfon::StripLight` names the zones:
`FrontStrip = [0x01]` — measured, it lights the front strip and the hand rest
together, follows red/green/blue, and goes dark on the off frames — `Ring =
[0x00, 0x02]`, `WholeBar = [0x5D]` (the vendor's own selector), and `All =
[0x00, 0x01, 0x02]`, which is what the page writes today, so behaviour is
unchanged until the UI grows a second control.

**Which zone the back strip is is still open.** A sequential per-zone test —
every zone of the chip taken in red for four seconds with the rest dark —
produced no pixel change in the camera's field at all (the constant ~2,350 red px
through every arm, including the "all off" baseline, is the FlyDigi LED the owner
asked to ignore), and zones `0x00` and `0x02` produced nothing the camera or the
owner's report could attribute. The back strip has not been inside the frame in
any position tried, so this is a sight problem, not a byte problem; the sequence
is scripted (`find-boxes.py`, and the per-zone loop in this session's log) to be
re-run in front of a view that covers the rear edge.

Ten mutation arms cover this layer (the corrected mode table, the zone split, the
logo bytes, plus the earlier colour-slot/brightness/Off/scoping arms) — all killed.

**Two claims in this section did not survive: the `Ring = [0x00, 0x02]` zone
assignment and the "watched cycling" entries for the strip's `0x08` and the
logo's `0x03`/`0x04`.** §23 supersedes them and says what replaced each.

## 23. The back strip is on the other chip — and the rig says so (2026-12-05 12:3x-13:0x, webcam lock-in on the notebook)

§22 left this open and guessed where to look ("a sight problem, not a byte
problem"). It was a byte problem: the back strip is not on the strip chip at all.

**Method note first.** The owner shook the table mid-sweep, so the run in flight
was discarded and re-gated. Two things came out of that:

- The pre-shake "zone `0x01` = 5,770 px" failed to reproduce (73 px) — **because
  my re-run's arm sent three frames where the baseline sent four** (it dropped
  `08 00 <z> 05 <pct> <mode> 01`). An arm that is not byte-identical to the
  baseline that established a signal is not the same arm. With the four-frame
  shape restored, zone `0x01` on `0d62:a21a` measured **7,124 px** against a
  nothing-written control of **129 px**.
- sshd on the notebook's own machine began refusing the key exchange outright
  (`kex_exchange_identification: read: Connection reset by peer`) after the sweep
  opened ~200 separate connections in two minutes. The box pings fine. All probe
  scripts now multiplex over one `ControlPath` socket with a bounded retry.

**The attribution run** (`rear2.py`, one address painted one colour, on/off
interleaved, phase means differenced; control floor 129 px, positive 7,124 px):

| write | px above floor | where |
|---|---|---|
| `0d62:a21a` zone `0x01` red | 7,124 | front strip + hand rest (x 702-811, y 347-586) |
| `0d62:a21a` zone `0x5D` blue | 2,680 | same front region |
| `0d62:a21a` zones `0x00`, `0x02` (slots `00` and `09`) | 68-387 | floor — **no light** |
| `0d62:a01a` zone `0x5D` blue | **5,169**, of which 5,120 in the rear region | the bar along the hinge/rear (x 377-555, y 257-367) |
| `0d62:a01a` zone `0x00`, `0x02` | 126, 222 | floor |

So the rear bar answers on `0d62:a01a` — the product upstream's own table
classifies as a **logo** device (`darfon::LOGO_PRODUCTS`), the same chip the lid
logo lives on — and the strip chip's `0x00`/`0x02`, which §22 had assigned to the
ring, do nothing at full brightness in either colour slot.

**Why a "zone 01" write on the logo chip looked like a result.** `14 01 00 …` on
that chip is not a zone frame: the logo's per-lamp colour frame is
`14 01 <lamp 1..3> R G B <tail> ck`, so the probe was repainting a **logo lamp** —
which is exactly where that arm's cluster sat (x 734, y 253 = the logo's position
in the frame, blue: mean RGB `(0, 5, 80)`). Painting the logo chip's zone numbers
in three different colours afterwards produced nothing measurable
(`z00` red 83.6, `z01` green 82.2, `z02` yellow 82.5 band luminance against a
dark band of 84.3): **on the logo chip only the whole-bar selector `0x5D` is a
bar address.**

**Animation: not resolvable with this rig, and one earlier reading retracted.**

- The first pass sampled 12 frames (~0.4 s) per arm and reported the modes as
  animating (static sd 0.81 vs breathing 2.46, rainbow 2.67, snake 2.39).
  **Void**: 0.4 s cannot separate a cycle from a fade-in or from drift, and the
  next design did not reproduce it.
- The arm-vs-arm pass (`rear5.py`, 90 frames ≈ 3 s per window, two windows per
  arm, static as the control): static sd 1.67 / colour-range 7.7; breathing 1.40-1.68,
  rainbow 1.56-1.66, wave 1.45-1.64, snake 1.45-1.67, ripple 1.44-1.68, strobe
  1.46-1.60, neon 1.41-1.68, lightning 1.50-1.66. **No mode exceeds the static
  arm.** Every mode does light (+5 to +7.7 band luminance over the dark 84.3).
- A chasing segment would keep the mean flat but move the lit **centroid**
  (`rear6.py`): static centroid sd 10.3 px with the lit count swinging
  3,725→7,733 px — the same scatter as every mode, and a >2× swing on an arm
  known to be steady. So that measurement describes the rig, not the light: a
  dim, partly occluded band at threshold `dark+14` is not resolvable.

The claim that stands: **the rear bar accepts the mode byte and lights steadily;
whether it visibly animates is unmeasured, because the visible part of it is
behind the lid in every camera position tried.** Settling it needs either the
notebook turned ~180° or an owner's eye.

**The same design re-tested the other two lights, and it cost §22 a claim.**

*Front strip* (`0d62:a21a` zone `0x01`, blue, ROI x 660-880 y 505-650) — this is
the well-posed case: the write raised band luminance from **191.8 to 233.7** and
lit **9,797-12,025 px**, so an animation would have somewhere to show. Against
the static arm (lum sd 2.40, channel travel ≤3.9, centroid sd 4.47):
`Snake 0x08` sd 2.42/2.46, travel ≤4.0, centroid 5.02/4.47; `Rainbow 0x03` sd
2.36/2.39, travel ≤3.9, centroid 4.41/4.05; `Breathing 0x01` sd 2.49/2.40, travel
≤4.1, centroid 4.05/4.00. **No mode beat 1.5× the static arm on any of the three
statistics, in both windows.** §22's "the front strip **cycled colour** at `0x08`"
therefore retracts — it came from a 0.4 s window. `StripEffect::Snake` is back to
`AppModeTable` provenance, with a cell pinning that.

*Logo* (`0d62:a01a` per-lamp frames): two attempts, **both invalid**, and recorded
as such rather than as evidence either way. The first wrote blue and measured the
logo ROI at `B 4.5 → 4.8` — the write never showed, so there was no positive
control and every "no cycling" line below it means nothing. The second tried to
derive the region from the lit subject (a green write against logo-off) and got
**16,904 px spanning x 0-1279, y 0-719**: whole-frame drift, not the logo. The
extent gate checked a minimum and no maximum, so it passed a degenerate region —
a gate hole worth fixing in any future run.

**Isolation, verified on the chassis once the control existed** (`split-check.py`,
mean luminance of each band over 25 frames):

| arm | front band | rear band |
|---|---|---|
| both dark | 181.8 | 75.4 |
| front only, red (`a21a` `0x01`) | **221.8 (+40.0)**, R 20→48 | 75.6 (**+0.2**) |
| rear only, blue (`a01a` `0x5D`) | 182.4 (**+0.7**) | **83.4 (+8.0)**, B 28→31 |
| after the off frames | 182.2 (+0.5) | 76.8 (+1.4) |

Each choice lights its own bar and nothing else, and `Off` takes both down. The
rear band's own response is small (+8.0) because it is spill, but the cross-talk
into it is smaller (+0.7) - and it is the front band's strong, well-posed signal
(+40.0) that makes the front arm a usable control for reading the rear arm's
near-nulls.

**Code consequence** (this pass, not a note): `darfon::StripLight` now names
`(chip, zone)` pairs — `FrontStrip = (Strip, 0x01)`, `RearBar = (Logo, 0x5D)`,
`All` = both — and `strip_command` returns `StripWrite` groups so a caller cannot
put the rear bar's bytes on the front's node. `magic_rgb::set_strip` opens a node
per group and tolerates a chassis that has only one of the two chips;
`installer`'s `find_darfon_ring` became `find_darfon_chip(chip)`. The dead
addresses (`a21a` `0x00`/`0x02`) are out of the written set, pinned by a cell
that fails if they come back.

## 24. Two things the split itself needed fixed (2026-12-05 14:0x-14:2x)

**1. `DeviceKind::Logo` is not a bar address.** The first version of the chip
split sent the rear bar's group to "the logo device" — and this repo's logo lookup
matches every Darfon logo product (`BA51`, `A00A`, `A01A`, `A54A`). On a chassis
whose logo is, say, `BA51` next to a strip chip, the default `All` would have
written `08 05 5d …` and `14 5d …` into a **logo-only** device, where `14 01 …` is
the per-lamp colour report; §23 showed exactly that collision producing a false
"zone 01" hit. That is a regression for models this lane has not touched, against
the standing instruction to keep other models intact.

Fixed by making the bar address name a *product set*: `darfon::BAR_CAPABLE_LOGO_PRODUCTS
= [0xA01A]` — the one probed — used both by `magic_rgb::strip_chip_node` (so
`set_strip` skips a logo chip that carries no bar) and by the installer's
`find_darfon_chip`. Two cells pin it, one of them against a planted sysfs tree
holding `BA51` + `A21A` (the logo node must be refused) and the same tree with
`A01A` (it must be addressed). Two mutation arms — widening the capable set back
to `LOGO_PRODUCTS`, and dropping the product check from the lookup — both killed.
Also removed: `LightBarMode::strip_light`, dead once the choice moved into state.

**2. The animation question, measured where it can be seen.** `rear-hue.py`
derives a mask from the rear bar's own blue response **inside the region §23
attributed it to** (7,434 px; the mask now has a maximum as well as a minimum —
an unbounded diff returned 173,825 px of whole-frame drift, which is the gate hole
§23 already records), then runs every mode with a **white** base, where a hue
cycle has nowhere to hide:

| mode | lum sd | channel travel R/G/B | max inter-channel gap |
|---|---|---|---|
| static `0x00` | 11.39 | 36.4 / 19.3 / 49.2 | 95.2 |
| rainbow `0x03` | 11.51 | 36.1 / 20.1 / 49.6 | 94.8 |
| snake `0x08` | 11.28 | 35.8 / 18.4 / 49.9 | 96.1 |
| breathing `0x01` | 11.85 | 36.4 / 20.5 / 51.1 | 94.7 |
| wave `0x04` | 11.26 | 35.0 / 19.5 / 49.6 | 95.4 |

Every mode sits within a few percent of the static arm on all three statistics.
Taken with the front-strip run (a strong +40.0 signal, same design) the position
is: **on this chassis no mode byte is seen animating either bar** — they light,
in the colour and brightness asked for, and hold. If the official app moves these
lights, the mechanism is the host-driven dynamic-lighting stream (§13, §20) rather
than the mode byte, and that is a layer this branch does not implement.

**The idle cycle and the two bars (2026-12-05 15:1x).** With two chips addressable,
`LightBarState::strip_select` leaked into a place it shouldn't govern: `blank()`
(the idle-timeout dark, and the exit look) wrote through the *saved* selection, so
a user on "front only" would idle the machine and leave the rear bar running — and
the reverse. Blanking is not a look the user chose a target for; it is the app
stopping the light it drives. Fixed in both directions, so the pair stays
consistent: `blank_state` forces both bars for the strip transport, and
`unblank_through` restores through `both_bars` — otherwise the bar the user is not
currently editing would go dark at idle and never come back. A cell asserts the
pair (`blank_and_unblank_address_the_same_bars_when_a_look_targets_one`), and its
first version failed for the right reason: with a *drawing* renderer the relight
goes through the renderer and the writer never runs, which is the split the
neighbouring cells already document.
**The report, run on the machine (2026-12-05 15:3x).** `predator-sense
--diagnose-lighting` on the PH18-73 now prints `USB front strip and hand rest:
/dev/hidraw5`, `USB rear bar: /dev/hidraw9`, `USB cover logo: /dev/hidraw9` and
the line saying the rear bar and the logo share that node. So the product gate
resolves on hardware, not just in the planted fixture: the front bar and the rear
bar are two nodes, and the rear bar's node is the logo's.


**Diagnostics said the wrong thing to a maintainer.** `--report` printed
`USB strip (rear)` for the `a2xx` node — §23 showed that node is the **front**
strip and hand rest, and the rear bar is a different chip. Now the report names
`USB front strip and hand rest`, `USB rear bar` and `USB cover logo`, prints the
rear-bar node only where it is bar-capable, and adds a line when the rear bar and
the logo share a node, so the repeated `/dev/hidrawN` reads as a fact about the
chip rather than a bug in the report.

## 25. The vendor captures' keyboard zones are not this keyboard's (2026-12-05 15:5x)

A lead from `kb-frames.py` over the official app's own captures: its keyboard
traffic addresses **zone `0x33`** (panel) and **`0x4F`** (WASD) with **mode `0x08`**
in the slot my grammar uses — `08 02 33 05 32 08 01`, `08 02 4f 05 32 08 01` — and
§19's "no `MAG_*` code animates this keyboard" sweep had written mode bytes to
**zone `0x01`**. If the device's animation zones were `0x33`/`0x4F`, §19 would be a
null at an unaddressed zone, exactly the §23 error class.

It is not. `kb-where.py` ran three arms against the dark reference and clustered the
response:

| arm | frames | response |
|---|---|---|
| 1 — what this lane sends | `14 00 00 ff ff ff 00` + `08 02 01 0a 64 00 00` + `08 02 01 05 64 00 01` | **21,432 px**, clusters at x 480-639 y 360-479 — the keyboard deck |
| 2 — the vendor's zone | `08 02 33 0a 64 00 00` + `08 02 33 05 64 08 01` | 4,241 px, largest cluster **168 px** at x 884-957, off the board |
| 3 — same, after the capture's opening handshake | `b1 00 …`, `88 00 …`, `08 02 00 00 …` first | 3,942 px, largest 175 px, still not the deck |

So on this chassis the panel zone is `0x01` — the zone §19 used — and the captures'
`0x33`/`0x4F` frames do nothing here (the handshake does not unlock them either).
Those numbers belong to another keyboard class or to the app's own preset indexing;
§19's conclusion — mode bytes on this keyboard select state, including dark, and no
mode was seen moving — stands on correct addressing. The scattered few-hundred-pixel
"responses" in arms 2 and 3 are scene drift, which is why the ROI/cluster gate is
what makes a null here meaningful at all.

## 26. The EC controller, read on the machine (2026-12-05 16:2x-16:4x, `--probe` as root)

The EC node was unreachable as the desktop user, and the reason is **not** a
missing rule: the lane's udev rule is already installed
(`/etc/udev/rules.d/99-predator-hid-rgb.rules`:
`SUBSYSTEM=="hidraw", KERNELS=="0018:0CF2:5130.*", MODE="0660", GROUP="input"`),
but `/etc/udev/rules.d/71-asense-hid.rules` — from the ASense lane — runs earlier
and **strongly assigns** the same node:

```
SUBSYSTEM=="hidraw", ATTRS{modalias}=="hid:b0018g*v00000CF2p00005130",
    TAG-="uaccess", OWNER:="root", GROUP:="root", MODE:="0600"
```

A `:=` assignment cannot be changed by any later rule, and stripping the
`uaccess` tag removes the logind ACL fallback. So the node is
`crw------- root root` by that policy, and no amount of adding our rule again
changes it. What was actually needed to *see* the device was a read as root,
which `--diagnose-lighting --probe` does (it opens read-only and writes nothing).

**What the EC is on this chassis** (`/dev/hidraw14`, `0018:00000CF2:00005130`,
`ENEK5130:00`, descriptor 1,202 B):

- Its top-level usage pages are `0xFF59` and `0xFF5A`; the `0xFF5A` collection is
  the one the official lighting libraries accept (`ec_lighting::USAGE_PAGE`).
- It exposes **Feature reports only** — 22 report ids, no input or output
  reports — in three identical families (`0x01-0x06`, `0x07-0x0C`, `0x0D-0x12`,
  sizes 22/2/28/50/9/1) plus `0xA1` (4), `0xA2` (1), `0xA3` (11), `0xA4` (10).
  Two independent descriptor walks (the app's own probe and a separate parser
  written for this note) agree on that inventory.
- `GET_REPORT` is answered for `0x01, 0x03, 0x07, 0x09, 0x0D, 0x0F, 0xA1` and for
  **no other id, at any buffer size 2..64** — a sweep, after both a size and a
  size+1 read had failed. So the other fifteen ids are refused by the device, not
  mis-sized by the caller. (The first sweep's "only 21 of 22 bytes usable" was an
  artifact of asking for one byte too many: at the declared size the reply is
  `[id, value]`.)
- `A1`, the target list the official app reads (`ec_lighting::REPORT_TARGET_LIST`),
  returns `01 65` — one target, id `0x65`, which the vendor's own table calls
  **`ModeKeyLED`** (`ec_lighting::target_name`).

**Can our rule win? Measured, no.** A temporary rule added after ASense's
(`99-tmp-predator-ec-test.rules`, `OWNER="subes", GROUP="input", MODE="0660"`), a
`udevadm control --reload-rules` and a change event scoped to that one device
left the node `crw------- root:root` and `open()` still `EACCES`. The file was
removed, reloaded and the state confirmed identical to before, so the experiment
left nothing behind. The two ways in are therefore: change ASense's rule (a
policy decision about who may touch lighting controllers on this box), or reach
the EC through the app's existing privileged helper — no machine-state change,
new code instead.

**Consequence for #106, and it narrows the work:** on this chassis the EC is *not*
another route to the lights in question — it advertises only the mode-key LED.
The front strip and hand rest are `0d62:a21a` zone `0x01`, the rear bar and the
cover logo are `0d62:a01a` (§21, §23). The EC lane, if it is ever built, is about
the mode-key light (and `0x64 TurboKeyLED` is in the vendor table but not
advertised here), and it needs either the app's existing root helper or a change
to ASense's rule — the latter being a policy call for the owner, not something to
do quietly on the way past.

## 27. Competing Acer lighting tools removed from the test machine (2026-12-05 16:4x-16:5x, the notebook, `sudo`, method: `systemctl disable --now` + `dkms remove` + files)

Owner's instruction: "just uninstall competing software completely for now", after the
EC node turned out to be locked by ASense's udev policy rather than by a missing
rule. What was on the box, found by inventory rather than assumption:

| tool | how it was installed | state before | action |
|---|---|---|---|
| ASense (`asense.service`/`.socket`, `/usr/libexec/asense`, **DKMS module `asense-rgb/0.4.0`**, `71-asense-hid.rules`) | local build (its `INSTALL-PROVENANCE.txt`: version 0.4.0, commit `3860157`, `origin=local-build`) | socket enabled, daemon active, module loaded | units disabled, `rmmod asense_rgb`, `dkms remove -m asense-rgb -v 0.4.0 --all`, `/usr/libexec/asense` + rule + `/usr/src/asense-rgb-0.4.0` removed |
| `linuwu_sense` (oneshot "unload at shutdown" unit + **DKMS `linuwu_sense/1.0`**) | dkms | enabled, module not loaded | unit removed, `dkms remove -m linuwu_sense -v 1.0 --all`, `/usr/src` tree removed |
| DAMX (`damx-daemon.service`, `/opt/damx` 117 MB) | manual | **enabled and running** (two `DAMX-Daemon` pids) | disabled, unit and `/opt/damx` removed |
| `acer-rgb` (this lane's own boot-time RGB stopgap: service + `/usr/local/bin/acer-rgb*` + `/etc/acer-rgb` + `90-acer-rgb.rules`) | manual | enabled, one-shot (already exited) | service and udev rule removed, binaries and config moved into the archive — its boot writes race predator-sense |
| `openrgb` (pacman `openrgb 1.1-1`, `openrgb.service`) | package | service **disabled**, not running | **left alone** (a pacman package for general RGB hardware, not a live competitor on this chassis) |
| `acer-turbo-pin.service` | manual | enabled, active | **kept** — it re-publishes the EC Turbo power budget (the NVIDIA TGP grant), not a lighting writer |

Everything was archived first: `~/claude-scratch/20261205-drop-competing/20261205-144426/`
holds `competing-files.tar.gz` (63,310,401 B: the binaries, unit files, `/etc/acer-rgb`,
the renamed ASense rule), copies of the four `asense_rgb.ko.zst` module files, `units.txt`
and `lsmod-before.txt`. Reinstall is: untar, `dkms install` the module trees back, restore
the unit files and `systemctl enable` them.

**Verified after (all as the desktop user, no sudo):** `lsmod | grep -c asense|linuwu` = 0,
competing units = 0, dirs = 0; all four HID nodes are `crw-rw---- root:input`
(`hidraw3` keyboard, `hidraw5` front strip, `hidraw9` rear bar + cover logo, `hidraw14` EC);
`--diagnose-lighting --probe` as the plain user now reaches the EC and prints
`0xFF59`/`0xFF5A`, `collection 0xFF5A:0001 <- EC lighting controller (PredatorSense 5.x)`
and its Feature-report inventory; the lane's two real-device strip cells still pass.

**One trap this leaves, and it matters for testing:** the desktop entry
`com.predator.sense.desktop` runs `/opt/predator-sense/predator-sense`, which is an
**installed build from 2026-11-28** — before every fix in this branch. Its
`predator-sense-boot-apply.service` is disabled so it does nothing at boot, but clicking
the menu icon would test the old binary and appear to disprove the new one. Either run
the lane build directly (`~/claude-scratch/20261204-psense-pr/upstream/predator-sense-gui/target/release/predator-sense`)
or install the lane build over `/opt/predator-sense`.

## 28. Turbo and PWM, run on the machine (2026-12-05 15:3x-16:0x)

The answer to "does Turbo/PWM work now" was not in the source, so it was measured.

**What the box actually had.** `/opt/predator-sense` held a 2026-11-28 install whose
`kernel/` tree is **not** this branch's: `md5sum` says `06d866ec…` for the installed
`facer.c` against `26dd0ac3…` for the lane's — the PH18-73 quirk entry is only in the
lane's file. And no Acer WMI-extras module was loaded at all: `lsmod` had no
`acer_wmi`/`facer`/`linuwu_sense`, `/sys/devices/platform/acer-wmi` did not exist,
`/sys/firmware/acpi/platform_profile` was absent, and there was no `acer` hwmon.
Loading the **mainline** `acer-wmi` proved the point: it created the platform device
but gave *no* `turbo_state`, *no* `platform_profile`, and *no* fan or PWM files — so
the earlier note in this file that "mainline acer-wmi already exposes `fan1_input`/
`fan2_input` and all five profiles" described a box that was running a community fork
of that driver, not mainline. (That fork, `linuwu_sense`, was among the tools the owner
then had removed; `asense_rgb`, which *was* loaded, is the same family.)

**What installing this branch's module did.** `dkms add . && dkms build/install -m facer -v 0.2`
against kernel `7.3.4-3-MANJARO` built and signed `facer`, `acer-wmi-battery` and
`acpi_ec`; with mainline unloaded and `blacklist acer_wmi` already in
`/etc/modprobe.d/blacklist-acer_wmi.conf`, `modprobe facer` logged:

```
facer: Acer Laptop ACPI-WMI Extras
facer: matched DMI quirk entry: Acer Predator PH18-73
```

and the interfaces appeared: `hwmon…/name = acer` with `fan1_input` (2216, 2331,
3272 RPM across the session), `fan2_input`, `pwm1`, `pwm1_enable = 2` (automatic),
`pwm2`, `pwm2_enable`; `/sys/firmware/acpi/platform_profile = performance` with the
choice list; and `/sys/devices/platform/acer-wmi/turbo_state` now **`-rw-r--r--`**
(mainline's was read-only `0444` at a different path), plus `thermal_profile = 5` and
`thermal_profile_supported = 0x73`.

**Behaviour, each step restored:**

| control | written | observed | restored |
|---|---|---|---|
| PWM | `pwm1_enable 2 → 1`, `pwm1 = 255` | fan1 **2331 → 3045 RPM** in 4 s | `pwm1_enable = 2` |
| Turbo | `turbo_state = 1` | reads back `1`; fan1 1653 RPM in that window | `turbo_state = 0` |
| Profile | `platform_profile = quiet` | reads `quiet`; fan1 2331 → **1662 RPM** | `performance` |

One measurement artefact worth recording: right after returning the fan to automatic,
`fan1_input` read **0**. Re-reading three seconds later gave 2348 and then 2524 RPM —
a tachometer sample settling after a forced speed change, not a stopped fan. Any harness
that samples once after a PWM change will mis-read it.

**An interaction this creates, and the code handles it correctly.** Loading the quirk
creates `/dev/acer-gkbbl-0` and `/dev/acer-gkbbl-static-0` (mode `0666`) **on the same
chassis whose bars are USB**. `--diagnose-lighting` with them present still reports
`light bar: USB strip (no WMI node on this chassis)` and the two Darfon nodes, because
`light_bar::transport()` asks the firmware (method 20) rather than trusting node
existence — which is why two comments in this branch that called the absence of that
node part of the chassis's identity have been corrected here: the node now exists on
this machine, and the discriminator was never the node.

**Still not proven:** loading at **boot**. `facer` carries three `wmi:` aliases and the
blacklist file exists, and an `rmmod`/`modprobe` cycle re-creates the hwmon and the fan
readings, so autoload on the WMI enumeration is the expected path; confirming it needs a
reboot, which was not done. There is no `/etc/modules-load.d/facer.conf` entry (the
installer's own module plan writes one only for modules it can guarantee, and an
unresolvable name there would fail `systemd-modules-load` on every boot).

**So:** Turbo, PWM and the profiles are now reachable and verified working on this
laptop through predator-sense's own module; the fan-RPM reading works; and the PR text
that called the quirk "experimental, not runtime-verified" can say it has been run on a
PH18-73, with the numbers above.

## 29. Boot-time autoload confirmed (2026-12-05 17:35, the notebook rebooted at the owner's instruction)

Pre-reboot state was recorded first (`uptime -s 2026-12-04 13:22:35`, `facer` loaded,
`acer_wmi` 0, `dkms status`: `facer/0.2, 7.3.4-3-MANJARO: installed`, no
`/etc/modules-load.d/facer.conf`, `blacklist acer_wmi` in
`/etc/modprobe.d/blacklist-acer_wmi.conf`). Reboot issued as
`ssh <box> 'sudo systemctl reboot'` with the ssh control master closed first — a
`nohup … reboot &` over ssh is a silent no-op and the post-check would then read the
*previous* boot's journal.

After the reboot (`uptime -s 2026-12-05 17:35:31`):

- **`facer` loaded by itself at 4.70 s**, with `matched DMI quirk entry: Acer Predator
  PH18-73`; `acer_wmi` still blacklisted and absent, and no `asense`/`linuwu` module.
  So the `wmi:` aliases plus the blacklist are sufficient — no
  `/etc/modules-load.d/facer.conf` is needed, which matters because an
  unresolvable name there would fail `systemd-modules-load` on every boot.
- Interfaces back without any userspace help: `acer` hwmon with `fan1_input`/`fan2_input`
  and `pwm1`/`pwm1_enable = 2`; `platform_profile = performance` with the six choices;
  writable `turbo_state`; both `gkbbl` nodes; all four HID nodes `crw-rw---- root:input`.
- Re-verified functionally after the reboot, each write restored: profile
  `performance → quiet → performance` (fan1 1972 then 1811 RPM), turbo `0 → 1 → 0`
  (fan1 1715 / fan2 1730 at `1`), and the EC's `A1` target list read as the desktop
  user without sudo: `a1 01 65 00` (one target, `0x65` = ModeKeyLED).
- `installer --status` now shows all four components ✓ — including **PredatorSense key**,
  which read ✗ before the reboot. The key path depends on the interface the quirk
  creates, so this is consistent with the module being loaded from boot rather than
  something having been installed in between (nothing was).
- **One kernel message to carry forward:** at 11.17 s the profile class logs
  `platform_profile: Failed to get profile for handler acer-wmi`, exactly once, while
  `power-profiles-daemon` is running — a first read that lands before the WMI method
  answers. Reads succeed consistently afterwards (three back-to-back reads returned
  `performance`), so any consumer, this app included, has to tolerate a failed early
  read rather than treat it as absence of support.

## 30. The keyboard's zones, re-measured with a camera that is actually on the deck (2026-12-05 17:5x-18:2x, mid's webcam, manual exposure)

**Instrument, before any of it means anything.** One capture in the WASD hunt
(`evidence/tool-wasd-blue.jpg`) was taken through the **notebook's own** `/dev/video0`,
which is the lid camera facing the user: it images the room, not the machine. That photo
and anything read out of it are void. The lane's other webcam numbers were taken on mid's
camera all along — what changed is that the owner has now pointed it at the deck, where it
gives a clean positive control: the panel write lights **33,199 px** with a red signature,
and a later blue write **19,925 px** at band mean RGB `(0,0,21)`. Exposure is now manual
(`auto_exposure=1`, `exposure_time_absolute=900`, `white_balance_automatic=0`).

All frames below are the app's own byte shapes on the `0xFF02` interface: report ID 0 plus
8 content bytes, `~sum` checksum, 20 ms between frames.

1. **The app's Static write lights the whole visible deck.** Headers `B1`, `08 02 00`;
   `08 02 01 0A 64`; effect `08 02 41 0A 64 00 00`; colour `14 00 00 ff ff ff 00` →
   **29,128 px**, x 406-717 y 282-518.
2. **Zone census from a dark deck.** `01` = 40,017 px, `02` = 35,177 px; `03 10 20 33 40 4E 4F 64`
   = 9-186 px each. Zeroing zone `01` from a lit deck takes away **29,142 px** — i.e. zone 01
   *is* the board.
3. **Zone `4F` is not the WASD block here.** Adding its brightness, effect and colour to an
   already-lit deck changed 838 px; zeroing it removed 634 px; and inside the window where
   WASD physically sits (x 450-580, y 340-430) mean luminance moved **+0.3** (587 of 11,700 px).
   That is noise. §25's finding that the vendor captures' per-key zones do not apply extends
   to `4F`.
4. **A slot sweep that latched, recorded as a failed design.** The colour-slot census
   (`14 00 <slot>`) reported the same 73,967 px for all fifteen slots — the first write stayed
   and the clears never proved darkness, so that run says nothing about slots. Two independent
   runs did show slot `0x01` producing **no measurable region**, so §16's
   "`0x01` = the WASD zone" is **withdrawn as a measurement**. The code does not change: with
   slot `0x00` the whole deck recolours (1 above), and that is what the panel needs.
   The rule this encodes: an arm has to verify its own dark baseline before its count means
   anything.
5. **The Sunrex per-key Direct frame is not what this app sends for `867B`.**
   `is_direct_keyboard` accepts `0x766A..=0x766E` only, so this keyboard takes the
   feature-frame path — a hypothesis of mine while reading `set_keyboard_effect`, refuted by
   the gate. Reproduced at byte level anyway: slots 0..101 red = 8,371 px; filling 102..125
   adds 2,321 px of scattered keys; painting the tail blue moves 4,352 px, also scattered.
6. **The WMI four-zone path answers and does nothing.** `/dev/acer-gkbbl-static-0` and
   `/dev/acer-gkbbl-0` (both 0666, created by this branch's quirk) accepted four
   `[zone, R, G, B]` writes and a mode-0 dynamic payload; `facer`'s own log shows
   **`status=AE_OK` for both methods on every call**, and the deck stayed dark — band mean
   RGB `(0,0,0)` — while the very next USB write lit 19,925 px on the same camera. So the
   README's "the gaming-keyboard method is known to answer here" is a statement about the
   *read*; the write is measured now, and it is dark.

**Still open — now with a mechanism, from the owner.** His verdict on a deck lit by the
app's own Static bytes is **WASD dark**, so the symptom is real and reproducible, and my
"29,128 px lit" is the rest of the board: those four keys sit outside what zone `01`
repaints, and no pixel count of mine isolated them. His observation is sharper than any
probe: **an animation reaches the WASD block while the rest of the board holds its last
static colour; a static colour write recolours the board and leaves WASD dark.** So the
effect frames (`08 02 <code> …`, codes `0x42`+) address something the colour frame
(`14 00 00 …`) does not, and the question is now "which static frame addresses the target
the effect frames already reach", not "is the block reachable at all".

Remaining candidates: this model's declared `magkey` function (the official capability
file lists `keyboard` **and** `magkey` separately, which would explain a group that
ignores keyboard colour writes outright); the `08 05 …` strip-style family on the
keyboard's other interfaces; or a colour slot that only lands once an effect is armed.

**Ground truth instead of candidates — the app's own wire (2026-12-05 19:3x).**
`hidlog.c` (an `LD_PRELOAD` shim logging every `HIDIOCSFEATURE`/`write()` with its node
path, self-tested against a known write) was attached to the installed build on a
headless `Xvfb :96`, and the page was driven by `xdotool` with every click verified by
the selected card's red border. The two states are **five identical frames apart by one
byte**:

```
Static      b1 …            08 02 00 …        08 02 01 0A 1f   08 02 41 06 1f 00 00   14 00 00 R G B 00
Breathing   b1 …            08 02 00 …        08 02 01 0A 1f   08 02 42 06 1f 00 00   14 00 00 R G B 00
colour      (the same five frames; only R G B of the last one changes: blue 14 8b f9, green 6f cf 52)
```

all on `/dev/hidraw3` (the `0xFF02` interface) at `0x1f` — the page's 31 % brightness.
So the animation that **does** reach WASD and the static that **does not** differ only in
byte 3 of the effect report: `0x41` against `0x42`. In the vendor's own family
`08 02 <zone> <sub> <pct> <mode> 01` that byte is a **zone**. This keyboard is reading the
app's `MAG_*` effect codes as zone numbers: `Static` arms zone `0x41`, where nothing is,
and `Breathing` arms zone `0x42`, where the WASD block answers. That is a naming error in
the app's table, not a missing transport - and it is the first explanation in this hunt
that predicts what the owner sees.

**Consequence for §19.** That section's "no `MAG_*` effect animates this keyboard"
stands as a measurement (the frames were sent and nothing moved), but its reading of
those bytes as *effects* is now in doubt: if byte 3 is a zone, the sweep armed zones
`0x40-0x4E` one at a time and found light where zones exist and none where they do not.
Any future effect work on this chassis has to decide that question per code, not reuse
the effect table.

**The arms, and what they answered** (`wasd-blue-arms.sh`: the board held **white** in
every arm and every candidate colour written **blue**, so the only possible signal was
four keys changing colour; six arms of 16 s, twice, the owner's eye as the sensor).

- **A** - the app's Static path: WASD dark.
- **B, C, D** - zone `0x42` armed with the Breathing byte (`08 02 42 06 …`), with the
  vendor's brightness frame (`08 02 42 0A …`), and with the zone-effect family at mode 0
  (`08 02 42 05 … 00 01`), each with a blue `14 42 00 …`: **WASD stayed dark**, and the
  panel visibly recoloured in those arms. So byte 2 of a colour frame is not a zone
  selector on this device - the byte that matters is the **slot**.
- **E - `14 00 01 00 00 ff 00`, nothing else: WASD BLUE.** **F** - the stopgap's zone-`4F`
  recipe with slot 01: dark. Re-run as Y1/Y2/Y3: **blue, off, blue**. The block is
  **colour slot `0x01`**, and the app has been writing only slot `0x00`.
- `wasd-bright.sh` and `wasd-bright2.sh`: **any** `08 02 4F 0A <percent>` frame - at 0 %,
  25 % and 100 %, written before or after the colour - left the block **off**. The vendor's
  per-zone brightness frame for that zone is not a brightness control here; the stopgap
  recipe lit the block through its colour frame and nothing else.
- `off-probe2.sh`: with both colour slots written and the colour left white, the app's
  `Off` frames (zone `01` percent at 0) darkened **panel and WASD together**, and the
  static arm brought WASD back blue. So the panel's zone-`01` brightness frame governs the
  block too, and `Off` needs no extra frame.

**Shipped in `f3970bc`.** `keyboard_reports` now writes the chosen colour **twice** for
`05af:867b` - slot `0x00` (panel) and slot `0x01` (block), each with its own checksum over
the byte that differs - and adds nothing else. Cells: the new
`the_wasd_block_gets_the_same_colour_in_its_own_slot` pins the frame count (6 against the
4 an unmeasured keyboard still sends), the shared RGB, the two slot bytes, both checksums,
and that **no** `4F` frame appears in the sequence; it is killed by setting `wasd_slot`
back to `None`, and the restore after that mutation was verified byte-identical. Gates:
protocol 131/0, GUI 1253 passed / 1 failed (the pre-existing mockup-width cell),
installer 157/0, ignored hardware cell 2/2, release rc=0.

**§16 restored, with the lesson kept.** Earlier today this section withdrew the reading
of byte 3 as `0x00` = panel / `0x01` = WASD, because camera runs found no region for slot
`0x01`. That withdrawal was the error: the camera resolves the panel (29,128 px lit) and
cannot resolve four keys inside it, so its null measured the instrument, not the device.
The claim stands on the owner's on/off/on observation instead. Rule for the fleet: check
the subject's size against the instrument's resolution **before** publishing a negative
from it - and when a person can see the subject, they are the instrument.

The one-byte Static/Breathing differential captured from the app (`08 02 41 …` against
`08 02 42 …`) stays recorded: it is real traffic, and it explained why animations reached
those keys while static did not - the block is armed by a different path than the panel -
but it was **not** the addressing fix, and arms B-D are what proved that.

## 31. Owner's acceptance pass on the fixed build (2026-12-05 20:2x, `/opt` at `f3970bc`)

Works, as reported from the machine:

- **Keyboard `Static` recolours the panel and the WASD block together**, and the brightness
  slider carries both; the fix is accepted.
- **`Off` works for every light control** - keyboard, both bars, the logo.
- **The cover logo "is now working perfectly"**, which is the per-lamp grammar plus the
  three effects the page now offers (`Static`, `Breathing`, `Snake`) with `Wave` removed.
- **The front bar's static colours are correct** ("work perfectly").

Two defects stay open:

1. **Keyboard animations still land on the WASD block only**; the panel keeps the last
   static colour. The captured traffic says why the split exists at all: the app's effect
   report arms a *zone* named by the effect byte (`08 02 41 …` / `08 02 42 …`), and zone
   `01` - the panel - never receives a mode. The vendor's per-zone family
   `08 02 01 05 <percent> <mode> 01` is the candidate carrier, but **which mode bytes
   animate this keyboard is untraced**: the 13-mode sweep in §19 found no movement, and
   that sweep is now known to have been arming zones rather than setting modes.
2. **The rear strip runs a rainbow whatever the Light bar page selects**, and the page's
   animation choices do not change it ("they always keep the same as static"). The
   same product's other two interfaces are `05 59 09 01` collections (Generic Desktop
   usage `0x59`), not vendor lighting channels, so this is not a wrong-interface write.
   The reference remains §23's measured-solid pair - `08 05 5D 05 <pct> 00 01` plus
   `14 5D 00 R G B 00`, which painted the bar a solid blue over 5,169 px - so the
   diagnosis is a byte diff between those frames and the app's own bar traffic, captured
   through the same `hidlog.c` logger with the page driven by verified clicks.

**Instrument state for this pass:** the mid camera had been moved off the deck again (the
frame showed a shelf and the chassis edge-on), so these judgements rest on the owner's eyes
and on the app's wire bytes, not on pixels - which is the right instrument for four keycaps
and a rear edge behind a hinge, and the wrong one for nothing else here.

**Instrument caveat, applied to this section.** The scene changed between the 29,128 px
measurement (18:1x) and a variance run at 18:4x: the same write then reported 669 lit px
and the only "moving" pixels were a 2 px column at the old band's left edge; the frame
showed a dark room. That variance run is **void**, and the rule it re-proves is that a
region is only valid for the frame it was derived from — re-derive after any move, and
re-run the known positive before believing any number.

## 32. On `0d62:a01a` the effect frame commits the colour, and two of my own harnesses proved it by failing (2026-12-05 21:0x-21:2x)

The rear strip and the cover logo share one chip, so the question became whether one
page's write owns the other's light. Two probes of mine answered a different question
first, because both were broken:

- `colour-order.sh` sent **colour frames only**, after a clear that set the strip's zone
  brightness to 0 % and its mode to `0x40`. The owner's answer - "always off" - was the
  harness, not the device. An arm has to arm its own subject.
- `colour-order3.sh` fixed the brightness but put the frames in the order
  **brightness/effect → colour**, and the strip stayed dark; the earlier
  `bar-shared-mode.sh` had used **colour → brightness/effect** and lit it (the owner saw
  the strip take a colour there). Same bytes, same zone, different order.

So the rule on this chip is: **the `08 05 <zone> 05 <pct> <mode> 01` frame commits the
colour that was written before it** - a colour write that arrives after it does not
repaint the light. That is why §23's solid blue needed the effect frame last, and it is
also the order the app's `strip_frames_for` already uses (brightness, colour, colour,
effect), so the page is not writing the wrong order; any probe that "reorders a group"
is measuring its own harness.

The remaining question - whether the logo's write steals the strip's colour when both
groups use the app's internal order - is what `group-order.sh` measures: G1 strip-group
first / logo-group last, G2 the reverse. Owner's readout recorded when it lands.

## 33. The rear strip and the cover logo are ONE light on `0d62:a01a` (owner's readout, 2026-12-05 21:2x)

`group-order.sh` kept each group's frames in the app's own order and swapped only the
order of the two groups - strip zone `0x5D` (blue) and logo zone `0x01` (green). The
owner's readout, in sequence:

- one group written, then the other: **the strip lit for a blink and went out** while the
  logo ran its effect;
- the reverse order: **the logo went out and the strip glowed green - the logo's colour** -
  for a few seconds;
- after the final clear: both off.

So a single colour state and a single mode state govern both lights on this chip, and
writing either group takes the other one away. That explains the two open complaints at
once:

1. **"The back strip is always on the same rainbow."** The logo's effect - which the owner
   confirms works, `Snake` cycling - is the *same* effect state the strip renders. There is
   no independent rear-bar effect to set, and writing the bar's frames re-commits the chip
   for the logo too.
2. **"Light bar animations don't seem to work, they always keep the same as static."** The
   page's bar frames cannot produce motion on this chip; the motion the logo shows comes
   from the lamp layer (§13), which this branch does not implement.

This is a placement problem, not a byte bug: the page models the rear bar as a second
addressable light on a chip that has only one light state. Options, in the order I would
take them - the first is a design fork and is the owner's call:

- **Model the truth:** on a chassis whose rear bar shares a chip with the logo, treat
  `logo + rear edge` as one light (one colour, one effect) - the "Which bar" choice then
  selects *where the colour is written*, not two independent lights - and say so in
  `--diagnose-lighting`.
- **Re-assert on every page:** whichever page writes last re-applies the other's setting, so
  the visible state matches the last thing the user chose (fragile: two pages, one state).
- **Implement the lamp layer** (§13's `00 41 01` + four bytes per lamp) if real, independent
  animation for these two lights is wanted. That is a lane of its own.

## 34. The rear strip's address is the logo chip's LAMP zone; `0x5D` is an effect selector that rainbows (2026-12-05 21:3x-22:0x, camera on the rear edge)

A working instrument at last: mid's RGB camera aimed at the acer's rear in a dark room,
manual exposure 2000-3000, with the strip's region derived from a **lit-minus-dark**
difference rather than guessed (1,195-5,417 px depending on framing; the logo sits
mid-frame, the strip is the band in the lower half). One frame says everything the earlier
reasoning could not: after writing the bar solid blue, **the lid logo came out blue and the
rear strip showed orange-blue-green along its length.**

Scored per write, on each light's own pixels (`two-light-sweep.py`; logo above y=430, strip
below; hue spread measured column by column along the bar):

| write on `0d62:a01a` | logo px / hue | strip px / hue / **spread** | reading |
|---|---|---|---|
| nothing (after off) | 309 / 220 | **0** | dark |
| lamp zone `01` colour blue + mode `0x01` | 337 / 220 | **1466 / 240 / 19** | **solid blue** |
| whole-bar `5D` colour only | 324 / 219 | 0 | nothing |
| whole-bar `5D` effect frame mode `0x00` | 334 / 218 | 1802 / 45 / **186** | rainbow |
| whole-bar `5D` effect frame mode `0x01` | — | 1716 / 45 / **197** | still rainbow |
| the app's rear-bar group (`5D` end to end) | 1614 / 190 | 2031 / 48 / **183** | rainbow |

The off frames take the strip to **0 px**, so it is on this chip and it is controllable -
what the app writes is simply the wrong address and the wrong numbering for it.

**Corrected architecture.** On a PH18-73 the lid logo and the rear edge are **one lamp
group** at zone `0x01` on `0d62:a01a`; `0x5D` is the chip's *effect selector*, and writing
an effect frame there starts a running effect that **ignores the colour** - which is exactly
the "back strip is always on the same rainbow" report, and why §33's shared-state
observation looked so strange from the page's point of view. The two Darfon chips also
number their effects differently: the strip chip's `Static` is `0x00` (measured on it), the
logo chip's lamp `Static` is `0x01`, and `Off` is `0x40` on both.

**What changed in the code.** `StripLight::RearBar` (and `All`) now address
`(StripChip::Logo, LAMP_ZONE = 0x01)` instead of `WHOLE_BAR`, and `strip_frames_for` picks
the mode byte per chip through `lamp_mode_id()` - the strip chip keeps `StripEffect::wire_id()`,
the logo chip gets `0x01` for everything except `Off` (`0x40`). A colour command never puts a
`0x5D` frame on the wire, and a cell asserts that for every effect the page offers. The
animated bytes are deliberately mapped to `Static` on the logo chip: at `0x5D` they rainbow
the whole group, and at the lamp zone they are not registered, so a solid colour is the only
behaviour that chip delivers there - recorded rather than hidden, and the bar page's
animation tiles are now known not to work on the rear bar of this chassis.

**Superseded.** §23's "the rear bar answers on `0d62:a01a` at the whole-bar selector
`0x5D`: 5,169 px, 5,120 of them in the rear region" measured the **logo's** pixels - the two
lights are in the same part of that frame, and the region then in use could not separate
them. §33's "one light state" is confirmed, with the reason: it is one lamp group.

**Accepted on hardware.** The owner's check on the installed build: the rear edge now holds
the colour the page picks. The one-lamp-group consequence is visible to him too and was the
thing he had already reported from the other side ("both lid logo and back strip have the
same effect") - it is the architecture, not a bug in the write.

**What that leaves measured-inert, stated plainly.** On the strip chip (`a21a`) no mode byte
animated the bar either: §23's re-run found no mode beating the static arm across two 3 s
windows, and the official app drives its bar animations as a host-side lamp stream over the
64-byte output report (§13), which this branch does not implement. So the Light bar page
currently offers effect tiles that, on a PH18-73, hold a colour. The honest options are to
drop those tiles for this chassis (as `Wave` was dropped from the logo page) or to implement
the lamp layer; the first is a one-line list change, the second is its own lane.

**The tile question is left to the maintainer (2026-12-05 23:3x).** A follow-up commit
removed the bar's animation tiles on this chassis; the owner's call was to keep them exactly
as the PR had them and let the project's author decide what to do about them, so that commit
is reverted here. What stands, unchanged, is the measurement and the honest labelling the
branch already had: `effects_are_unseen` drives `Lights::other_bar`, which strips the effect
icons to the neutral mark and stops the preview animating them, and §34 says in prose that no
mode byte moves these lights. Selecting an effect on a PH18-73 sends a frame the device
stores and echoes; on the rear chip that frame is what starts the rainbow. A maintainer who
prefers to hide or clamp those tiles has the numbers here to decide on.
