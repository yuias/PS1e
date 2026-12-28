# PS1e

A PlayStation 1 emulator written in Rust. Software-rasterized GPU, SPU with
reverb and XA audio, CD-ROM with mechanical timing, GTE, MDEC, memory
cards, an LLDB-compatible remote debugger, and a lockstep automation
interface.

A PlayStation BIOS image (512 KiB, e.g. SCPH-1000) is required and not
included.

## Download

The [releases page](https://github.com/yuias/PS1e/releases) has a `.zip` for
Windows (x86-64) and a `.dmg` for macOS 14.2 or later (Apple silicon), each
holding `ps1e`, `psxctl` and this documentation.

The macOS binaries are not notarized, so macOS refuses to open them at first.
Copy them out of the disk image and clear the quarantine flag:

```
xattr -d com.apple.quarantine ps1e psxctl
```

## Build

Requires a recent stable Rust toolchain.

```
cargo build --release
```

Produces `ps1e` (emulator) and `psxctl` (automation client) in
`target/release/`.

## Run

```
ps1e [--bios <path>] [--disc <image>] [--memcard <path>]
```

A disc image is either a `.cue` sheet or a raw image of 2352-byte sectors
(`.bin`, `.img`); only the `.cue` extension is treated specially.
2048-byte sector images are not supported — they would need sector
reconstruction.

Without `--disc`, the BIOS shell runs. The machine starts running as soon
as the window opens. The window shows the display, with a menu bar for run
control and a status bar underneath. Emulation covers run/pause, step,
hardware reset (a power cycle; the disc and memory card stay in, and the
machine keeps running), save/load state and screenshots; View toggles
fullscreen, the side pane, the TTY console and the VRAM viewer, and resizes
the window to a display height; Help lists the current key bindings.

The side pane has a tab each for Settings (scaler, master volume, keyboard
bindings, GPU command log), Cheats, Memory (a viewer and a value scanner)
and CPU registers. It is open on the first launch; its width and whether it
is shown are remembered. The TTY console and the VRAM viewer always start
hidden.

"Insert disc..." swaps the disc the way the console does: the drive opens,
the file picker comes up, and the drive closes on whatever was picked —
cancelling puts the old disc back. Emulation never stops, so this works
mid-game, and from the BIOS menu the console boots the disc on its own,
just as it does on hardware.

| Keys | |
|---|---|
| Arrows | D-pad |
| Z / X / S / D | Cross / Circle / Square / Triangle |
| W / R / E / U | L1 / R1 / L2 / R2 |
| V / C | Start / Select |
| F5 / F9 | Save / load state |
| F11 / F12 | Fullscreen (Esc leaves) / screenshot |

A gamepad, if one is connected, drives the same pad in parallel with the
keyboard: face buttons to Cross/Circle/Square/Triangle, shoulders and
triggers to L1/R1/L2/R2, D-pad and Start/Select as labelled. Analog
sticks do nothing yet — the emulated controller is a digital pad.

Settings > Input > Keyboard opens a controller diagram with a box against
every button: click one and press a key to bind it. A key bound to two
buttons is outlined in red, which is allowed but rarely meant. OK writes
the bindings back and they persist with the rest of the settings.

The pad and the save/load hotkeys are also rebindable by hand; see the
`[keys]`, `[pad]` and `[hotkeys]` tables under
[Configuration](#configuration). Fullscreen and screenshot are fixed.

A screenshot writes the displayed frame as `screenshot_<epoch>.bmp` in the
working directory, the same encoding as headless `--dump-frame`.

Save states snapshot the full machine to `state0.sst` next to the memory
card image. The BIOS, disc image and memory card are not part of a state
and carry over on load.

## Configuration

`config.toml` is searched at `<exe_dir>/config/config.toml`, then
`~/.config/PS1e/config.toml`. A commented template is generated on first
run. CLI flags override the file.

```toml
bios = "path/to/bios.bin"   # required to run
volume = 0.5                # master volume, 0.0..1.0
memcard = "memcard0.mcr"    # created and formatted automatically
cheats = false              # apply the .cht beside the disc image

[keys]                      # digital pad; egui key names
cross = "Z"
start = "V"

[pad]                       # gamepad; gilrs button names
cross = "South"
start = "Start"

[hotkeys]                   # frontend shortcuts
save_state = "F5"
load_state = "F9"
```

Key names are the ones egui reports: letters and digits as themselves
(`"X"`, `"1"`), arrows as `"Up"`/`"Down"`/`"Left"`/`"Right"`, plus
`"Enter"`, `"Backspace"`, `"Space"`, `"F1"`..`"F35"`. Omitted buttons keep
their defaults, and an unrecognized name falls back to the default with a
warning in the log.

Gamepad names are the `gilrs::Button` variants: `"South"`, `"East"`,
`"North"`, `"West"`, `"DPadUp"`..`"DPadRight"`, `"LeftTrigger"`,
`"LeftTrigger2"`, `"RightTrigger"`, `"RightTrigger2"`, `"Start"`,
`"Select"`, `"LeftThumb"`, `"RightThumb"`, `"Mode"`, `"C"`, `"Z"`.

## Headless mode

```
ps1e --headless [--cycles N] [--disc <image>] ...
```

Runs without a window and prints a run summary (TTY output, pc, frame
count, audio and CD statistics). Useful flags:

| Flag | |
|---|---|
| `--cycles N` | CPU cycles to run (default 30,000,000) |
| `--input <file>` | Replay an input script: `<start-sec> <dur-sec> <BTN+BTN>` per line, `#` comments |
| `--mash-start` | Tap START/CROSS periodically to advance menus |
| `--dump-frame <p>` / `--dump-vram <p>` | Write the display frame / full VRAM as BMP |
| `--dump-wav <p>` | Write captured audio as WAV |
| `--log-gpu` | Decode every GP0/GP1 command to the log |
| `--peek <hex>` | Hex dump 96 bytes of RAM at the end of the run |
| `--memcard <p>` | Use this memory card image instead of the config's (created if missing); `none` inserts a blank card with no file behind it |

## Debugger (LLDB / GDB)

```
ps1e --headless --debug-port 9001 --wait-debugger
```

The stub speaks the gdb-remote serial protocol with LLDB as the primary
client (`target.xml`, `qHostInfo`, `qRegisterInfo`); plain GDB works too.
`--wait-debugger` holds execution at the reset vector until a client
attaches. Also available in the GUI.

```
(lldb) gdb-remote localhost:9001
(lldb) breakpoint set --address 0x80010000
(lldb) continue
```

Registers, memory read/write, software breakpoints, single-stepping and
interrupt are supported. Memory reads are side-effect-free (MMIO is not
dispatched). Disassembly requires an LLVM build that includes the Mips
target.

## Automation (LLM / scripting)

```
ps1e --headless --control-port 9002 [--disc <image>]
```

The emulator runs in lockstep: it advances only when commanded, so every
observation is deterministic. `psxctl` sends one command per invocation
over TCP:

```
psxctl run 20s                # advance (frames by default; s/c suffixes)
psxctl run 3v                 # exactly three vblanks; state shows vblanks= and video=
psxctl press START 30         # hold buttons for 30 frames, then release
psxctl seq CROSS:2 none:1 CROSS:2  # two button-down edges in one round trip
psxctl until 80100000 1 eq 0x63 max 600v  # skip ahead until a byte changes to 0x63
psxctl input set UP           # hold until changed; applied during run
psxctl input clear            # release everything held
psxctl reset                  # power-cycle; disc and memory card stay in
psxctl frame shot.bmp         # dump the current display frame
psxctl frameb png             # frame as base64 PNG over the socket
psxctl vram vram.bmp          # dump the full 1024x512 VRAM
psxctl peek 801ffc38 64       # hex dump memory (side-effect-free)
psxctl peekb 80000000 2097152 # whole RAM as base64
psxctl peekm 80100000:4 bfc00000:2  # several ranges, one base64 line each
psxctl poke 80100000 deadbeef # write RAM
psxctl scan start 2 exact 100 # new scan for a 16-bit value
psxctl scan filter decreased  # narrow against the last pass
psxctl scan list 20           # first 20 hits, hex, with the last-pass value
psxctl disc open              # open the drive lid
psxctl disc close game.cue    # close it on a new image (or bare: the old one)
psxctl tty                    # TTY output since the last call
psxctl cheat list             # cheats from the disc's .cht, and the master switch
psxctl cheat apply on         # nothing applies until this is on
psxctl cheat on 0             # toggle one cheat; the marker goes back to the file
psxctl loadexe probe.exe      # side-load a PS-X EXE over the running BIOS
psxctl savestate s.sst        # snapshot; loadstate restores it
psxctl savestate @0           # in-memory slot (0-15); loadstate @0 restores it
psxctl state                  # pc, cycles, frames, held buttons, display
psxctl quit
```

`psxctl help` lists the full command set.

A typical agent loop: `press`/`run` → `frame`/`peek`/`tty` → decide →
repeat, with `savestate`/`loadstate` for branching exploration. The
control port and the debugger can be active simultaneously; execution
commands are refused while a debugger is attached.

`loadexe` runs a program on the real BIOS without a disc: it boots to the
shell entry point, where the kernel jump tables are up, then hands the
machine over to the executable the way the shell would after reading one
off a disc. Add `now` (`psxctl loadexe probe.exe now`) to skip that wait on
a machine already run past the shell entry — the BIOS passes through it
once, so the wait would otherwise time out.

## Limitations

- DMA channel 5 (expansion port / PIO) is not implemented. No retail
  software uses it; transfers on it are logged and ignored.
- Video timing follows the display region, resolution and display
  window, but is derived from the cycle count rather than real GPU
  scanout: interlaced fields are rounded to whole scanlines, and the
  dotclock counter does not drop the fractional dot at the end of a
  scanline the way the hardware does.
- The controller is a digital pad, so a gamepad's analog sticks are not
  read. Memory cards respond on slot 1 only; slot 2 is empty.
- Four GameShark code types are parsed but not applied, because what they
  do is documented too loosely to guess at. See
  [docs/CHEATS.md](docs/CHEATS.md).

## Cheats

GameShark codes from a `.cht` beside the disc image, off until switched
on. See [docs/CHEATS.md](docs/CHEATS.md).

## Architecture

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## License

MIT. See [LICENSE](LICENSE). The release archives also contain third-party
code, whose licenses are in their `THIRD-PARTY-NOTICES.txt`.
