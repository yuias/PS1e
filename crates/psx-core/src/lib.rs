//! psx-core: platform-independent PlayStation 1 emulator core.
//!
//! No windowing, graphics-API or I/O dependencies live here; frontends
//! (native, wasm) drive [`PsxSystem`] and present its output.

pub mod bus;
pub mod cdrom;
pub mod cheats;
pub mod cpu;
pub mod dma;
pub mod gpu;
pub mod mdec;
pub mod memcard;
pub mod scheduler;
pub mod sio;
pub mod spu;
pub mod timers;
pub mod tty;

use bus::Bus;
use cpu::Cpu;
use scheduler::EventKind;
use tracing::info;
use tty::Tty;

/// CPU clock: 33.8688 MHz.
pub const CPU_CLOCK_HZ: u64 = 33_868_800;
/// NTSC field, in CPU cycles. A nominal unit for callers that need a
/// stable "one frame" figure; the running machine follows the display
/// mode's [`gpu::VideoTiming`], which is longer in PAL.
pub const CYCLES_PER_FRAME: u64 = gpu::VideoTiming::NTSC.cycles_per_frame();
/// Where the BIOS shell hands control to the executable it has loaded.
/// Reaching it means the kernel jump tables are up, so it is the earliest
/// point at which [`PsxSystem::load_exe`] has something to hand over to.
pub const SHELL_ENTRY: u32 = 0x8003_0000;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct PsxSystem {
    pub cpu: Cpu,
    bus: Bus,
    cycles: u64,
    next_sample: u64,
    #[serde(skip)]
    tty: Tty,
    /// Frontend-owned, applied at the vblank edge. Not machine state, so
    /// not serialized; it rides in [`Ambient`] instead.
    #[serde(skip)]
    cheats: cheats::CheatList,
    /// Master switch over the table above. The core defaults to applying
    /// what it was handed; it is the frontend that defaults to off, so
    /// that a file dropped beside an image cannot change a run on its own.
    #[serde(skip)]
    cheats_enabled: bool,
}

/// Everything the frontend owns and the machine merely holds: the BIOS
/// image, the disc in the drive, the memory card, the GPU command-log
/// switch and the TTY capture. None of it is machine state, so none of it
/// is serialized, and all of it must survive every rebuild of the machine
/// (state load, reset). [`PsxSystem::take_ambient`] and
/// [`PsxSystem::set_ambient`] are the single carry path; anything added
/// here is carried everywhere by construction.
#[derive(Default)]
pub struct Ambient {
    pub bios: Box<[u8]>,
    pub disc: Option<cdrom::Disc>,
    pub memcard: memcard::MemCard,
    pub log_gpu: bool,
    pub tty: Tty,
    pub cheats: cheats::CheatList,
    pub cheats_enabled: bool,
}

/// Save-state file magic + format version. Bump the version on any change
/// to a serialized struct.
const STATE_MAGIC: &[u8; 4] = b"PS1E";
const STATE_VERSION: u16 = 14;

/// Cheap content fingerprint (FNV-1a) to flag cross-BIOS state loads.
fn bios_fingerprint(bios: &[u8]) -> u32 {
    bios.iter().fold(0x811c_9dc5u32, |h, b| {
        (h ^ *b as u32).wrapping_mul(0x0100_0193)
    })
}

impl PsxSystem {
    pub fn new(bios: Vec<u8>) -> Result<Self, String> {
        Ok(Self::with_bus(Bus::new(bios)?))
    }

    fn with_bus(mut bus: Bus) -> Self {
        bus.scheduler.schedule(CYCLES_PER_FRAME, EventKind::VBlank);
        Self {
            cpu: Cpu::new(),
            bus,
            cycles: 0,
            next_sample: spu::CYCLES_PER_SAMPLE,
            tty: Tty::default(),
            cheats: cheats::CheatList::default(),
            cheats_enabled: true,
        }
    }

    /// Detach the frontend-owned assets, leaving defaults behind. Pair with
    /// [`PsxSystem::set_ambient`] around anything that replaces the machine.
    pub fn take_ambient(&mut self) -> Ambient {
        Ambient {
            bios: std::mem::take(&mut self.bus.bios),
            disc: self.bus.cdrom.take_disc(),
            memcard: std::mem::take(&mut self.bus.sio.memcard),
            log_gpu: self.bus.gpu.log_commands,
            tty: std::mem::take(&mut self.tty),
            cheats: std::mem::take(&mut self.cheats),
            cheats_enabled: self.cheats_enabled,
        }
    }

    /// Install the frontend-owned assets. Any disc already in the drive is
    /// replaced outright, not swapped through the lid (see
    /// [`PsxSystem::open_shell`]).
    pub fn set_ambient(&mut self, ambient: Ambient) {
        self.bus.bios = ambient.bios;
        self.bus.cdrom.set_disc(ambient.disc);
        self.bus.sio.memcard = ambient.memcard;
        self.bus.gpu.log_commands = ambient.log_gpu;
        self.tty = ambient.tty;
        self.cheats = ambient.cheats;
        self.cheats_enabled = ambient.cheats_enabled;
    }

    /// Power-cycle the machine, keeping the ambient assets.
    pub fn reset(&mut self) {
        let ambient = self.take_ambient();
        *self = Self::with_bus(Bus::build(Box::default()));
        self.set_ambient(ambient);
    }

    /// Replace the cheat table. Survives state loads and resets through
    /// [`Ambient`], so the frontend sets it once per disc.
    pub fn set_cheats(&mut self, cheats: cheats::CheatList) {
        self.cheats = cheats;
    }

    pub fn cheats(&self) -> &cheats::CheatList {
        &self.cheats
    }

    /// Master switch over the cheat table.
    pub fn set_cheats_enabled(&mut self, on: bool) {
        self.cheats_enabled = on;
    }

    pub fn cheats_enabled(&self) -> bool {
        self.cheats_enabled
    }

    /// Switch GP0/GP1 command decoding to the log on or off.
    pub fn set_gpu_log(&mut self, on: bool) {
        self.bus.gpu.log_commands = on;
    }

    /// Total elapsed CPU cycles since reset.
    pub fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Serialize the complete machine state. The [`Ambient`] assets are
    /// *not* included: the frontend owns them, and rolling back the memory
    /// card would corrupt real saves.
    pub fn save_state(&self) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(8 * 1024 * 1024);
        out.extend_from_slice(STATE_MAGIC);
        out.extend_from_slice(&STATE_VERSION.to_le_bytes());
        out.extend_from_slice(&bios_fingerprint(&self.bus.bios).to_le_bytes());
        postcard::to_extend(self, out).map_err(|e| format!("serialize failed: {e}"))
    }

    /// Restore a state produced by [`PsxSystem::save_state`], carrying over
    /// the current [`Ambient`] assets.
    pub fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        let (header, body) = data
            .split_at_checked(10)
            .ok_or("state file too short".to_string())?;
        if &header[..4] != STATE_MAGIC {
            return Err("not a PS1e save state".into());
        }
        let version = u16::from_le_bytes(header[4..6].try_into().unwrap());
        if version != STATE_VERSION {
            return Err(format!(
                "state version {version} not supported (expected {STATE_VERSION})"
            ));
        }
        let fingerprint = u32::from_le_bytes(header[6..10].try_into().unwrap());
        if fingerprint != bios_fingerprint(&self.bus.bios) {
            tracing::warn!("state was saved with a different BIOS image; expect instability");
        }
        let mut new: PsxSystem =
            postcard::from_bytes(body).map_err(|e| format!("deserialize failed: {e}"))?;
        // Only after the decode succeeded: a bad file must not eat the disc
        new.set_ambient(self.take_ambient());
        *self = new;
        Ok(())
    }

    /// TTY output retained so far (kernel `putchar`); see [`Tty`] for the
    /// retention rule.
    pub fn tty_output(&self) -> &str {
        self.tty.text()
    }

    /// TTY output written after monotonic position `pos`, plus the next
    /// position. Survives state loads, resets and buffer trimming, unlike
    /// an index into [`PsxSystem::tty_output`].
    pub fn tty_since(&self, pos: u64) -> (&str, u64) {
        self.tty.since(pos)
    }

    /// GPU state for the frontend to read (frame buffer, VRAM, timing).
    /// Mutation only happens through the GP0/GP1 commands the CPU issues.
    pub fn gpu(&self) -> &gpu::Gpu {
        &self.bus.gpu
    }

    /// Interrupt controller state (I_STAT/I_MASK), for status reporting.
    pub fn irq(&self) -> &bus::Irq {
        &self.bus.irq
    }

    /// CD-ROM drive state (XA decode counters, drive status).
    pub fn cdrom(&self) -> &cdrom::Cdrom {
        &self.bus.cdrom
    }

    /// SPU state; see [`PsxSystem::drain_audio`] to pull generated samples.
    pub fn spu(&self) -> &spu::Spu {
        &self.bus.spu
    }

    /// Controller/memory-card port state (held buttons, memory card).
    pub fn sio(&self) -> &sio::Sio {
        &self.bus.sio
    }

    /// Main RAM, for memory viewers and scanners.
    pub fn ram(&self) -> &[u8] {
        &self.bus.ram
    }

    /// The BIOS image currently installed.
    pub fn bios(&self) -> &[u8] {
        &self.bus.bios
    }

    /// The memory card in slot 1.
    pub fn memcard(&self) -> &memcard::MemCard {
        &self.bus.sio.memcard
    }

    /// Side-load a PS-X EXE image over the running machine.
    ///
    /// This is the shortcut the BIOS shell would otherwise take after
    /// reading the executable off a disc, so the caller must let the BIOS
    /// reach the shell entry point ([`SHELL_ENTRY`]) first — the kernel must
    /// have set up its jump tables, or the loaded program has nothing to
    /// call. [`PsxSystem::run_until_pc`] is the wait to put in front of it.
    /// Used to run test executables that never ship as disc images.
    pub fn load_exe(&mut self, exe: &[u8]) -> Result<(), String> {
        const HEADER_SIZE: usize = 0x800;
        if exe.len() < HEADER_SIZE || &exe[..8] != b"PS-X EXE" {
            return Err("not a PS-X EXE image".into());
        }
        let word = |off: usize| u32::from_le_bytes(exe[off..off + 4].try_into().unwrap());

        let pc = word(0x10);
        let gp = word(0x14);
        let dest = word(0x18);
        let size = word(0x1c) as usize;
        let (bss, bss_size) = (word(0x28), word(0x2c) as usize);
        let sp = word(0x30).wrapping_add(word(0x34));

        let body = exe
            .get(HEADER_SIZE..HEADER_SIZE + size)
            .ok_or_else(|| format!("EXE declares {size} bytes of body but is truncated"))?;
        let base = (dest & (bus::RAM_SIZE as u32 - 1)) as usize;
        if base + size > bus::RAM_SIZE {
            return Err(format!("EXE at {dest:#010x} does not fit in RAM"));
        }
        self.bus.ram[base..base + size].copy_from_slice(body);

        // The shell zero-fills bss before jumping; programs rely on it.
        let bss_base = (bss & (bus::RAM_SIZE as u32 - 1)) as usize;
        if bss_size > 0 && bss_base + bss_size <= bus::RAM_SIZE {
            self.bus.ram[bss_base..bss_base + bss_size].fill(0);
        }

        self.cpu.set_pc(pc);
        self.cpu.regs[28] = gp;
        if sp != 0 {
            self.cpu.regs[29] = sp;
            self.cpu.regs[30] = sp;
        }
        Ok(())
    }

    /// Step until the pc reaches `target`, giving up after `max_cycles`.
    /// Returns whether it arrived.
    ///
    /// The pc only passes *through* a given address for one instruction, so
    /// a caller that advances in chunks cannot catch it with an equality
    /// test at a chunk boundary; this checks every instruction instead.
    /// Pair it with [`SHELL_ENTRY`] to park a fresh machine where
    /// [`PsxSystem::load_exe`] can take over. Note that a machine already
    /// past the shell entry will never reach it again — the BIOS executes
    /// it once — so this is for booting, not for re-synchronising.
    pub fn run_until_pc(&mut self, target: u32, max_cycles: u64) -> bool {
        let end = self.cycles + max_cycles;
        while self.cycles < end {
            if self.cpu.pc == target {
                return true;
            }
            self.step();
        }
        self.cpu.pc == target
    }

    pub fn insert_disc(&mut self, disc: cdrom::Disc) {
        self.bus.cdrom.insert_disc(disc);
    }

    /// Open the drive lid, stopping the drive and flagging the shell as
    /// open. Pair with [`PsxSystem::close_shell`] to swap a disc while a
    /// game runs — resetting instead would defeat the point.
    pub fn open_shell(&mut self) {
        self.bus.cdrom.open_shell(self.cycles);
        self.bus.arm_cdrom();
    }

    /// Close the lid, optionally over a new disc (`None` keeps the current
    /// one, e.g. when the user cancels the picker).
    pub fn close_shell(&mut self, disc: Option<cdrom::Disc>) {
        self.bus.cdrom.close_shell(disc);
    }

    /// Update controller state (bits per [`sio::button`], set = pressed).
    pub fn set_buttons(&mut self, buttons: u16) {
        self.bus.sio.buttons = buttons;
    }

    /// Drain generated audio samples (interleaved i16 stereo) into `out`.
    pub fn drain_audio(&mut self, out: &mut Vec<i16>) {
        self.bus.spu.drain_output(out);
    }

    /// Mutable access to the memory card in slot 1, e.g. to poll
    /// [`memcard::MemCard::take_dirty`] for a pending save.
    pub fn memcard_mut(&mut self) -> &mut memcard::MemCard {
        &mut self.bus.sio.memcard
    }

    /// Replace the memory card in slot 1, e.g. once the frontend has loaded
    /// or freshly created the card image.
    pub fn set_memcard(&mut self, card: memcard::MemCard) {
        self.bus.sio.memcard = card;
    }

    /// Side-effect-free byte read for debuggers and memory viewers; see
    /// [`bus::Bus::peek8`].
    pub fn peek8(&self, addr: u32) -> Option<u8> {
        self.bus.peek8(addr)
    }

    /// Side-effect-free byte write for debuggers; see [`bus::Bus::poke8`].
    pub fn poke8(&mut self, addr: u32, val: u8) -> bool {
        self.bus.poke8(addr, val)
    }

    /// Execute one instruction, serve the events it made due, then route CD
    /// audio and generate SPU samples.
    pub fn step(&mut self) {
        self.observe_tty();
        self.bus.now = self.cycles;
        self.cpu.step(&mut self.bus);
        // 1 pipeline cycle per instruction plus the wait states its bus
        // accesses accumulated (I-cache hits in cached segments are free)
        self.cycles += 1 + std::mem::take(&mut self.bus.penalty);

        // Most instructions have nothing due; keep the servicing out of line
        // so this path stays small
        if self.bus.scheduler.is_due(self.cycles) {
            self.serve_events();
        }

        let bus::Bus {
            cdrom, spu, irq, ..
        } = &mut self.bus;
        // Route decoded XA audio into the SPU's CD input. Cap the SPU-side
        // level so backlog stays in the drive's buffer, where it throttles
        // further sector reads (see cdrom back-pressure).
        while spu.cd_in_level() < 9_408 {
            let Some(l) = cdrom.xa_out.pop_front() else {
                break;
            };
            let r = cdrom.xa_out.pop_front().unwrap_or(0);
            spu.push_cd_audio(l, r);
        }
        while self.cycles >= self.next_sample {
            spu.generate_sample(irq);
            self.next_sample += spu::CYCLES_PER_SAMPLE;
        }
    }

    /// Serve every event due at the current cycle. Collects first, then
    /// services each component once, so a re-arm at a past deadline is seen
    /// by the next instruction rather than looping here.
    #[inline(never)]
    fn serve_events(&mut self) {
        // VBlank is handled inline because it always reschedules into the
        // future
        let now = self.cycles;
        let mut cdrom_due = false;
        let mut sio_due = false;
        let mut timers_due = [false; 3];
        while let Some(event) = self.bus.scheduler.pop_due(now) {
            match event {
                EventKind::VBlank => self.vblank(),
                EventKind::Cdrom => cdrom_due = true,
                EventKind::Sio => sio_due = true,
                EventKind::Timer(idx) => {
                    // A corrupt state file can carry any index; ignore it
                    // rather than panic mid-run
                    if let Some(due) = timers_due.get_mut(idx as usize) {
                        *due = true;
                    }
                }
            }
        }
        if cdrom_due {
            let bus::Bus { cdrom, irq, .. } = &mut self.bus;
            cdrom.service(now, irq);
            self.bus.arm_cdrom();
        }
        if sio_due {
            let bus::Bus { sio, irq, .. } = &mut self.bus;
            sio.service(now, irq);
            self.bus.arm_sio();
        }
        // Deriving the video timing is not free; skip it when no timer is due
        if timers_due.contains(&true) {
            let timing = self.bus.gpu.video_timing();
            for (idx, &due) in timers_due.iter().enumerate() {
                if due {
                    let bus::Bus { timers, irq, .. } = &mut self.bus;
                    timers.catch_up(idx, now, timing, irq);
                    self.bus.arm_timer(idx);
                }
            }
        }
    }

    /// Run for roughly `cycles` CPU cycles.
    pub fn run_cycles(&mut self, cycles: u64) {
        let end = self.cycles + cycles;
        while self.cycles < end {
            self.step();
        }
    }

    /// Run until `n` more vblanks have fired, stopping right after the edge
    /// (the instruction whose event pop raised it has completed).
    pub fn run_vblanks(&mut self, n: u64) {
        let target = self.bus.gpu.frame_count.saturating_add(n);
        while self.bus.gpu.frame_count < target {
            self.step();
        }
    }

    /// Vblanks since reset: the GPU's frame counter.
    pub fn vblanks(&self) -> u64 {
        self.bus.gpu.frame_count
    }

    fn vblank(&mut self) {
        let timing = self.bus.gpu.video_timing();
        self.bus.irq.raise(0);
        self.bus.gpu.vblank(self.cycles);
        // The cartridge got control once a frame, and this is the only
        // vblank edge in the tree. It has to be here rather than in the
        // worker loop: the gdb server drives `step()` directly, so a
        // frontend-side hook would quietly stop applying under the
        // debugger.
        if self.cheats_enabled {
            self.cheats.apply(&mut self.bus);
        }
        // Close out the field under the old origin before the next line
        // moves it: `catch_up` applies the origin in effect to its whole
        // interval, so the boundary has to be crossed one field at a time.
        self.bus
            .timers
            .sync_all(self.cycles, timing, &mut self.bus.irq);
        self.bus.timers.set_frame_origin(self.cycles);
        self.bus
            .scheduler
            .schedule(self.cycles + timing.cycles_per_frame(), EventKind::VBlank);
    }

    /// Observation-only PC watch on the kernel entry points (A0h/B0h/C0h).
    /// Mirrors TTY output into the log and debug UI and traces interesting
    /// kernel calls, without altering execution — safe for LLE BIOS bring-up.
    fn observe_tty(&mut self) {
        let pc = self.cpu.pc & 0x1fff_ffff;
        if pc != 0xa0 && pc != 0xb0 {
            return;
        }
        // An interrupt taken here returns to the entry, which would record
        // the call a second time. Asked before the step rather than reported
        // by it, to keep the check off the per-instruction path.
        if self.cpu.sample_interrupt(&self.bus) {
            return;
        }
        let call = self.cpu.regs[9]; // $t1 selects the kernel function
        if pc == 0xb0 {
            let (a0, a1) = (self.cpu.regs[4], self.cpu.regs[5]);
            match call {
                // OpenEvent(class, spec, mode, func) / EnableEvent(event)
                0x08 => tracing::debug!(target: "psx_core::kernel",
                        "OpenEvent(class={a0:#010x}, spec={a1:#06x})"),
                0x0c => tracing::debug!(target: "psx_core::kernel",
                        "EnableEvent({a0:#010x})"),
                _ => tracing::trace!(target: "psx_core::kernel", "B0({call:#04x}, {a0:#x})"),
            }
        }
        let is_putchar = (pc == 0xa0 && call == 0x3c) || (pc == 0xb0 && call == 0x3d);
        if is_putchar {
            let ch = self.cpu.regs[4] as u8 as char; // $a0
            if let Some(line) = self.tty.push(ch) {
                info!(target: "psx_core::tty", "{line}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn system() -> PsxSystem {
        let mut sys = PsxSystem::new(vec![0; bus::BIOS_SIZE]).unwrap();
        sys.set_gpu_log(true);
        sys.insert_disc(cdrom::Disc::new(vec![0; 2352]).unwrap());
        sys.bus.sio.memcard.data[0] = 0x4d;
        for c in "boot\n".chars() {
            sys.tty.push(c);
        }
        sys
    }

    fn assert_ambient_intact(sys: &PsxSystem) {
        assert!(sys.bus.gpu.log_commands);
        assert!(sys.bus.cdrom.has_disc());
        assert_eq!(sys.bus.sio.memcard.data[0], 0x4d);
        assert_eq!(sys.bus.bios.len(), bus::BIOS_SIZE);
        assert_eq!(sys.tty_output(), "boot\n");
    }

    #[test]
    fn ambient_assets_survive_a_state_load() {
        let mut sys = system();
        sys.run_cycles(1000);
        let saved_at = sys.cycles();
        let state = sys.save_state().unwrap();
        sys.run_cycles(1000);
        sys.load_state(&state).unwrap();
        assert_ambient_intact(&sys);
        assert_eq!(sys.cycles(), saved_at);
    }

    #[test]
    fn a_bad_state_file_keeps_the_ambient_assets() {
        let mut sys = system();
        let mut state = sys.save_state().unwrap();
        state.truncate(state.len() / 2);
        assert!(sys.load_state(&state).is_err());
        assert_ambient_intact(&sys);
    }

    #[test]
    fn reset_keeps_the_ambient_assets_and_restarts_the_machine() {
        let mut sys = system();
        sys.run_cycles(1000);
        sys.reset();
        assert_ambient_intact(&sys);
        assert_eq!(sys.cycles(), 0);
        assert_eq!(sys.cpu.pc, 0xbfc0_0000);
    }

    #[test]
    fn run_vblanks_stops_right_after_each_edge() {
        let mut probe = PsxSystem::new(vec![0; bus::BIOS_SIZE]).unwrap();
        probe.step();
        let slack = probe.cycles();

        let mut sys = PsxSystem::new(vec![0; bus::BIOS_SIZE]).unwrap();
        sys.run_vblanks(1);
        assert_eq!(sys.vblanks(), 1);
        assert!(CYCLES_PER_FRAME <= sys.cycles() && sys.cycles() < CYCLES_PER_FRAME + slack);

        let before = sys.cycles();
        sys.run_vblanks(1);
        assert_eq!(sys.vblanks(), 2);
        let delta = sys.cycles() - before;
        assert!(CYCLES_PER_FRAME <= delta && delta < CYCLES_PER_FRAME + slack);
    }

    #[test]
    fn timer_irq_fires_on_its_cycle_without_register_access() {
        let mut probe = PsxSystem::new(vec![0; bus::BIOS_SIZE]).unwrap();
        probe.step();
        let slack = probe.cycles();

        // Arms timer 2 for an IRQ at target 0x8000 on the system clock, then
        // spins with no further access to any timer register: the scheduler
        // wake-up, not a register read, is what has to deliver the IRQ.
        let program: [u32; 7] = [
            0x3c08_1f80, // lui   $t0, 0x1f80
            0x3409_8000, // ori   $t1, $zero, 0x8000
            0xad09_1128, // sw    $t1, 0x1128($t0)   timer 2 target
            0x3409_0010, // ori   $t1, $zero, 0x0010 IRQ on target
            0xad09_1124, // sw    $t1, 0x1124($t0)   arms; pc 0x80010010
            0x0800_4005, // loop: j loop             (0x80010014)
            0x0000_0000, // nop (delay slot)
        ];
        let mut sys = PsxSystem::new(vec![0; bus::BIOS_SIZE]).unwrap();
        for (i, word) in program.iter().enumerate() {
            for (j, byte) in word.to_le_bytes().into_iter().enumerate() {
                sys.poke8(0x8001_0000 + (i * 4 + j) as u32, byte);
            }
        }
        sys.cpu.set_pc(0x8001_0000);

        let mut armed = None;
        let limit = 2 * CYCLES_PER_FRAME;
        while armed.is_none() || sys.irq().stat & (1 << 6) == 0 {
            if armed.is_none() && sys.cpu.pc == 0x8001_0010 {
                armed = Some(sys.cycles());
            }
            sys.step();
            assert!(sys.cycles() < limit, "timer 2 IRQ never fired");
        }
        let delta = sys.cycles() - armed.unwrap();
        assert!(0x8001 <= delta && delta < 0x8001 + slack);
    }

    #[test]
    fn repeat_mode_timer_raises_once_per_crossing_across_frames() {
        // Timer 2 at system clock / 8, repeat mode, reset-on-target, target
        // 0x1000: every crossing should raise an IRQ, not just one per
        // vblank as the old per-instruction tick collapsed them into.
        let program: [u32; 14] = [
            0x3c08_1f80, // lui   $t0, 0x1f80
            0x3409_1000, // ori   $t1, $zero, 0x1000
            0xad09_1128, // sw    $t1, 0x1128($t0)   timer 2 target
            0x340c_ffbf, // ori   $t4, $zero, ~0x40  I_STAT ack word
            0x3409_0258, // ori   $t1, $zero, 0x0258 src=2, repeat, reset-on-target, IRQ on target
            0xad09_1124, // sw    $t1, 0x1124($t0)   arms
            0x8d0a_1070, // loop: lw $t2, 0x1070($t0) I_STAT
            0x0000_0000, // nop
            0x314a_0040, // andi  $t2, $t2, 0x40
            0x1140_fffc, // beq   $t2, $zero, loop
            0x0000_0000, // nop (delay slot)
            0xad0c_1070, // sw    $t4, 0x1070($t0)   ack
            0x1000_fff9, // beq   $zero, $zero, loop
            0x0000_0000, // nop (delay slot)
        ];
        let mut sys = PsxSystem::new(vec![0; bus::BIOS_SIZE]).unwrap();
        for (i, word) in program.iter().enumerate() {
            for (j, byte) in word.to_le_bytes().into_iter().enumerate() {
                sys.poke8(0x8001_0000 + (i * 4 + j) as u32, byte);
            }
        }
        sys.cpu.set_pc(0x8001_0000);

        let mut raises = 0u64;
        let mut prev = sys.irq().stat;
        let start_frames = sys.vblanks();
        while sys.vblanks() < start_frames + 10 {
            sys.step();
            let stat = sys.irq().stat;
            if stat & !prev & (1 << 6) != 0 {
                raises += 1;
            }
            prev = stat;
        }
        assert!((165..=180).contains(&raises), "raises = {raises}");
    }

    #[test]
    fn putchar_interrupted_at_its_entry_is_recorded_once() {
        let handler: [u32; 6] = [
            0x3c1a_1f80, // lui   $k0, 0x1f80
            0xaf40_1070, // sw    $zero, 0x1070($k0) ack every I_STAT bit
            0x401a_7000, // mfc0  $k0, EPC
            0x0000_0000, // nop
            0x0340_0008, // jr    $k0
            0x4200_0010, // rfe   (delay slot)
        ];
        let mut sys = PsxSystem::new(vec![0; bus::BIOS_SIZE]).unwrap();
        for (i, word) in handler.iter().enumerate() {
            for (j, byte) in word.to_le_bytes().into_iter().enumerate() {
                sys.poke8(0x8000_0080 + (i * 4 + j) as u32, byte);
            }
        }
        sys.cpu.set_pc(0x8000_00a0);
        sys.cpu.regs[9] = 0x3c; // $t1: putchar
        sys.cpu.regs[4] = 'A' as u32; // $a0
        sys.cpu.cop0.sr = 1 << 10 | 1; // hardware line unmasked, IEc
        sys.bus.irq.mask = 1;
        sys.bus.irq.raise(0);

        sys.step();
        assert_eq!(sys.cpu.pc, 0x8000_0080);
        assert_eq!(sys.tty_output(), "");

        // The handler, then the entry instruction it returns to
        for _ in 0..handler.len() + 1 {
            sys.step();
        }
        assert_eq!(sys.cpu.pc, 0x8000_00a4);
        assert_eq!(sys.tty_output(), "A");
    }

    #[test]
    fn tty_cursor_survives_load_and_reset() {
        let mut sys = system();
        let (first, pos) = sys.tty_since(0);
        assert_eq!(first, "boot\n");
        let state = sys.save_state().unwrap();
        sys.load_state(&state).unwrap();
        sys.reset();
        for c in "later\n".chars() {
            sys.tty.push(c);
        }
        assert_eq!(sys.tty_since(pos).0, "later\n");
    }
}
