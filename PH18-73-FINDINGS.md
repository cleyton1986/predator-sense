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

## 5. The effect numbering is the app's own `SupportedEffect`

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
`0x06` means `RAIN_DROP` here and Scanner there. Two consequences in the code:
the strip's modes go through `darfon::StripEffect`, and the app's `Strobe` and
`Scanner` are **not offered** on a strip chassis at all, because this
numbering has no spelling for them.

The `MAG_*` half of the same enum is what `magic_rgb::KeyboardEffect` already
sends for the keyboard (`0x40..0x51`) - an independent confirmation that the
numbering in that module was read correctly.

## 6. What the patch does

1. **`protocol/src/darfon.rs`** (new): the two product classes, the vendor
   usage page `0xFF01`, the three frame builders, the effect numbering, the
   zone sequence and the read-back comparison. In `protocol` rather than the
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
   stop an animation here. And because only two of its thirteen effects have
   been watched as light, the strip joins the PH16-72/PH18-72 case of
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

Tests: 22 new cells (frame bytes, the read-back rule, the product split, a
planted sysfs topology where the refusing interface is listed first, the
mode-name table the daemon and the page must agree on, the strip's mode list,
the config record parse). The two `Off` behaviours - WMI rewriting it to Static,
the strip keeping its own code - are pinned against each other so neither can
be "fixed" into the other's chassis by accident.

Measured on the same machine, tag `v0.4.8-preview` before the patch and after
it:

| crate | before | after |
|---|---|---|
| `predator-sense` (GUI) | 1221 passed, 1 failed, 9 ignored | 1233 passed, 1 failed, 9 ignored |
| `predator-sense-protocol` | not run separately (7 of the 22 cells are new there, all green) | 128 passed, 0 failed |
| `predator-sense-installer` | (not run separately) | 156 passed, 0 failed |

The one failure is the same cell in both runs -
`ui::lighting::columns::tests::two_columns_take_the_mockups_widths`, a
GTK-layout width assertion unrelated to lighting hardware, already red on the
untouched tag on this machine (GTK 4.24.1, libadwaita 1.10.0). +12 in the GUI crate, +7 in
`protocol` and +3 in `installer` is exactly what this change adds.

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
- **Transports split by purpose.** The class calls `hid_send_feature_report`
  (34 call sites through the hidapi import at `0x180011200`) for mode and
  colour, and `hid_write` (6 sites at `0x180011210`) with a length of
  **65 bytes** - the interface's 64-byte output report. The animation the
  vendor service applies with `fps` rides the output report, not the feature
  report this branch writes.

The class also registers its effects as (name, code, flags) triples. Read out
of that registration code - first dword is the effect id, second the flags
word:

| effect | logo class (`a01a` family) | light bar + ring class (`a21a` family) |
|---|---|---|
| OFF | `0x10`, 0x64 | `0x10`, 0x64 |
| STATIC | `0x01`, 0xd1 | `0x01`, 0xd1 |
| BREATHING | `0x02`, 0xd1 | `0x02`, 0xd1 |
| SNAKE | `0x03`, 0xd3 | `0x57`, 0xd3 |
| WAVE | `0x04`, 0x97 | — |
| NEON | `0x05`, 0x91 | — |
| SWIPING | `0x07`, 0xd7 | `0x61`, 0xd7 |
| DAZZLING | — | `0x0a`, 0xd7 |
| RIPPLE | — | `0x58`, 0xd7 |
| RAINDROP | — | `0x59`, 0xd7 |
| FIREBALL | — | `0x5b`, 0xd7 |
| ROWWAVE | — | `0x5d`, 0xd7 |
| RACING | — | `0x5e`, 0xd7 |
| PINGPONG | — | `0x5f`, 0xd7 |
| SPROUTING | — | `0x62`, 0xd7 |
| DISCO | — | `0x63`, 0xd7 |

Read this as **what the vendor's software knows**, not as a wire format: the
step from these ids to the bytes of an actual report was not traced, and it
would be irresponsible to publish one as the other. What *is* pinned on
hardware stays what §4-§5 record - the effect-report byte `0x00` holds a
colour and `0x40` stops the animation, both watched on the machine, and both
echoed back by the device. Note also that the ring's advertised list
(Dazzling, Firework, Garden, RowWave) is only partly present in the class:
`Firework` and `Garden` have no string in this DLL at all, so they are
service-level names mapped onto something else.

Practical consequence for this project: an effects page for this light should
not be built from the scenario enum (`SupportedEffect`) - three different
numberings already exist for the same names, and only two codes have been
seen to do anything on the wire. The per-lamp output report is where the real
feature lives, and reaching it means tracing one of these registration
records through to the `hid_write` buffer.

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

### What each class knows, from its own code window

Names registered inside the address window of each class (windows are taken
around the class's device-name anchor, so a name that bleeds across a window
edge is an artefact of the split, not a claim about that device):

| class | anchor | effect names in its window |
|---|---|---|
| Keyboard | `0x180007fd3` | STATIC, OFF, BREATHING, WAVE, SNAKE, RIPPLE, NEON, RAINDROP, LIGHTNING, SPOT, STAR |
| Logo | `0x180009a83` | OFF, STATIC, BREATHING, SNAKE, WAVE, NEON, SWIPING |
| Light bar | `0x18000b0b3` | OFF, STATIC, BREATHING, SNAKE, ROWWAVE, RACING, RIPPLE, SWIPING, RAINDROP, FIREBALL |
| Infinity ring | `0x18000cfe3` | the above plus SPROUTING, DISCO, DAZZLING, PINGPONG |

The ring's class knows **14** effect names while the app's runtime inventory
of this machine advertised **5** for it (Dazzling, Firework, Garden, RowWave,
Off). `Firework` and `Garden` appear nowhere in this DLL, so they are
service-level labels mapped onto something in the list above rather than
driver effects - one more reason not to equate the app's UI vocabulary with
the wire.
