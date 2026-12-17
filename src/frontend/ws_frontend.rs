//! Browser and debugger share one machine, owned by this thread. Socket workers
//! deliver remote CD reads synchronously requested by the core. Execution jobs yield between
//! instruction slices. Remote viewers share a full-frame cache sampled on demand at up to 20 Hz.
//! Logs use caller-owned offsets, so readers never consume each other's data.
use super::disk_files;
use super::keys::{InputKey, inject_input_key, parse_named_key};
use super::media::{Image, ImageKind, MEDIA_LIMIT, Upload};
use super::protocol::*;
use super::ws;
use r86::devices::Ps2ButtonState;
use r86::machine::{GuestStepStatus, Machine};
use r86::remote_cd::{RemoteCd, Stats as RemoteStats};
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Reply {
    text: String,
    binary: Option<Arc<[u8]>>,
    close: bool,
    unsolicited: bool,
}
impl Reply {
    fn text(text: String) -> Self {
        Self {
            text,
            ..Self::default()
        }
    }
}

struct WsSession {
    slice_steps: u64,
    serial_cursor: u64,
    mouse_buttons: Ps2ButtonState,
    tablet_buttons: u8,
    record: Option<Arc<fs::File>>,
    held_keys: Vec<(InputKey, String)>,
}

impl WsSession {
    fn new(slice_steps: u64, record: Option<Arc<fs::File>>) -> Self {
        Self {
            slice_steps,
            serial_cursor: 0,
            mouse_buttons: Ps2ButtonState::default(),
            tablet_buttons: 0,
            record,
            held_keys: Vec::new(),
        }
    }

    fn hello(&self, machine: &Machine) -> String {
        #[cfg(debug_assertions)]
        let profile = ",\"profiling\":true";
        #[cfg(not(debug_assertions))]
        let profile = "";
        format!(
            "{{\"type\":\"hello\",\"ok\":true,\"version\":1,\"engine\":\"{}\",\"step\":{},\"slice_steps\":{},\"capabilities\":[\"run-steps\",\"run-until-step\",\"wait-text\",\"wait-serial\",\"type\",\"keydown\",\"keyup\",\"send-scancodes\",\"mouse-move\",\"mouse-button\",\"mouse-mode\",\"pointer\",\"usb-tablet\",\"display-mode\",\"power-button\",\"text-snapshot\",\"status\",\"hash-frame\",\"screenshot\",\"wait-frame-stable\",\"resume\",\"pause\",\"reset\",\"frame\",\"logs\",\"diagnostics\",\"memory\",\"memory-write\",\"release-input\",\"guest-bytes\",\"media\",\"media-remote\",\"media-tools\",\"power-on\",\"power-off\",\"files\",\"quit\"]{profile}}}",
            machine.engine_label(),
            machine.step_count(),
            self.slice_steps
        )
    }

    fn handle_text(
        &mut self,
        reply: &mut Reply,
        machine: &mut Machine,
        cmd: &str,
        message: &str,
    ) -> Result<bool, String> {
        match cmd {
            "guest-bytes" => reply.text = guest_bytes_json(machine, true),
            "send-scancodes" => {
                let hex = json_string(message, "hex")?
                    .ok_or_else(|| "send-scancodes missing hex".to_string())?;
                let bytes = parse_hex_bytes(&hex)?;
                machine.inject_scancode_set2(&bytes);

                self.record_line(&format!(
                    "{{\"step\":{},\"cmd\":\"send-scancodes\",\"hex\":\"{}\"}}",
                    machine.step_count(),
                    json_escape(&hex)
                ))?;
                reply.text = format!(
                    "{{\"type\":\"ack\",\"ok\":true,\"cmd\":\"send-scancodes\",\"step\":{},\"applied_step\":{},\"bytes\":{}}}",
                    machine.step_count(),
                    machine.step_count(),
                    bytes.len()
                );
            }
            "text-snapshot" => {
                reply.text = text_snapshot_json(machine, true);
            }
            "hash-frame" => {
                let frame = capture_frame(machine)?;
                reply.text = frame_hash_json(machine.step_count(), &frame, true);
            }
            "screenshot" => {
                let frame = capture_frame(machine)?;
                reply.text = frame_hash_json(machine.step_count(), &frame, true);
                let binary = ws::encode_rgba_frame(
                    machine.step_count(),
                    frame.width,
                    frame.height,
                    frame.stride,
                    &frame.pixels,
                );
                reply.binary = Some(binary.into());
            }
            "quit" => {
                reply.text = format!(
                    "{{\"type\":\"bye\",\"ok\":true,\"step\":{}}}",
                    machine.step_count()
                );
                return Ok(false);
            }
            other => return Err(format!("unknown command {other}")),
        }
        Ok(true)
    }

    fn take_serial_hex(&mut self, machine: &Machine) -> String {
        let (bytes, end) = machine.serial_since(self.serial_cursor);
        self.serial_cursor = end;
        hex_encode(bytes)
    }

    fn record_line(&mut self, line: &str) -> Result<(), String> {
        record_line(self.record.as_deref(), line)
    }
}

fn record_line(file: Option<&fs::File>, line: &str) -> Result<(), String> {
    if let Some(mut file) = file {
        file.write_all(line.as_bytes())
            .and_then(|_| file.write_all(b"\n"))
            .and_then(|_| file.flush())
            .map_err(|err| format!("failed to write websocket record: {err}"))?;
    }
    Ok(())
}

struct Client {
    session: WsSession,
    reply: Arc<mpsc::SyncSender<Reply>>,
    remote: Arc<Mutex<RemoteSlot>>,
}

#[derive(Default)]
struct RemoteSlot {
    // One insertion per dedicated connection: late binary data has no disc id.
    disc: Option<RemoteCd>,
    closed: bool,
}

enum Request {
    Connect(usize, mpsc::SyncSender<Reply>, Arc<Mutex<RemoteSlot>>),
    Command(usize, String),
    /// A binary frame: the next chunk of this client's media upload.
    Data(usize, Vec<u8>),
    Disconnect(usize),
}

const TEXT_QUEUE_LIMIT: usize = 4096;

// Accepted text is a discrete command, unlike a held physical key: it survives
// the sender disconnecting, so the one-shot CLI can enqueue while paused.
// Keep whole commands in order and at most TEXT_QUEUE_LIMIT remaining bytes.
struct PendingText {
    client: usize,
    text: String,
    offset: usize,
}

struct Service {
    clients: BTreeMap<usize, Client>,
    tablet_position: (u16, u16),
    running: bool,
    // The browser's ACPI request may complete many slices later. A reset
    // starts a new boot and must not inherit the request.
    shutdown_boot: Option<u64>,
    job: Option<Job>,
    #[cfg(debug_assertions)]
    profile: Option<Profile>,
    last_stop: String,
    failures: VecDeque<String>,
    last_shutdown_step: Option<u64>,
    events: VecDeque<(u64, String)>,
    event_next: u64,
    frame: Option<Arc<[u8]>>,
    frame_size: (u32, u32),
    frame_pixels: Vec<u8>,
    frame_time: Instant,
    frame_id: u64,
    text_queue: VecDeque<PendingText>,
    /// At most one virtual-media upload at a time, across all clients.
    upload: Option<Upload>,
    /// Name of the disc inserted through this server, if any.
    media_name: Option<String>,
    remote: Option<RemoteCd>,
    remote_stats: Option<RemoteStats>,
    tools_iso: PathBuf,
    /// Where uploaded discs are saved (the handheld VM's tmp folder); None keeps
    /// them in memory.
    save_dir: Option<PathBuf>,
    /// A disc this server inserted or ejected, until the owner takes it.
    disc_change: Option<Option<PathBuf>>,
    /// A file being uploaded into the powered-off VM's disk.
    file_put: Option<FilePut>,
    /// Finite debugger jobs are available (r86-run's own loop steps them).
    jobs: bool,
    /// mouse-mode "relative": clients capture the mouse even while the guest
    /// tool takes absolute input. Shared by all clients.
    mouse_relative: bool,
}

/// A file being copied onto the powered-off VM's disk.
struct FilePut {
    owner: usize,
    path: String,
    size: usize,
    received: usize,
}

fn bus_diagnostics_json(machine: &Machine) -> String {
    let limit = r86::machine::BUS_PAGE_LOG_LIMIT;
    let pages = machine.bus_warning_pages().map(|p| format!(
        "{{\"space\":\"{}\",\"page\":{},\"count\":{},\"suppressed\":{},\"muted\":{},\"last_address\":{},\"last_write\":{},\"last_value\":{},\"last_step\":{}}}",
        p.space.name(), p.address & !4095, p.count, p.count - p.logged,
        p.count >= limit, p.address, p.write, p.value, p.step
    )).collect::<Vec<_>>().join(",");
    let sources = machine
        .bus_warning_instruction_pages()
        .map(|(page, p)| {
            format!(
                "{{\"page\":{page},\"count\":{},\"suppressed\":{},\"muted\":{}}}",
                p.count,
                p.count - p.logged,
                p.count >= limit
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"page_size\":4096,\"log_limit\":{limit},\"pages\":[{pages}],\"instruction_pages\":[{sources}]}}"
    )
}

fn cpu_shutdown_json(shutdown: &r86::machine::CpuShutdown) -> String {
    format!(
        "{{\"step\":{},\"execution\":{{\"running\":false,\"stop\":{{\"kind\":\"triple-fault\",\"message\":\"{}\"}}}},\"reset\":true,\"cpu_dump\":\"{}\",\"vga_dump\":\"{}\",\"serial_hex\":\"{}\"}}",
        shutdown.step,
        json_escape(&format!("{:?}", shutdown.error)),
        json_escape(&shutdown.cpu_dump),
        json_escape(&shutdown.vga_dump),
        hex_encode(&shutdown.serial),
    )
}

fn undefined_opcodes_json(machine: &Machine) -> String {
    let records = machine.undefined_opcodes().map(|record| {
        let bytes = record.bytes.iter().map(|byte| byte.map_or_else(
            || "null".into(), |byte| byte.to_string(),
        )).collect::<Vec<_>>().join(",");
        format!(
            "{{\"address\":{},\"eip\":{},\"first_step\":{},\"count\":{},\"cs\":{},\"cpl\":{},\"bytes\":[{}]}}",
            record.address, record.eip, record.step, record.count, record.cs, record.cpl, bytes,
        )
    }).collect::<Vec<_>>().join(",");
    format!(
        "{{\"limit\":{},\"records\":[{}]}}",
        r86::machine::UNDEFINED_OPCODE_LIMIT,
        records
    )
}

impl Service {
    fn new() -> Self {
        Self {
            clients: BTreeMap::new(),
            tablet_position: (0, 0),
            running: false,
            shutdown_boot: None,
            job: None,
            #[cfg(debug_assertions)]
            profile: None,
            last_stop: "null".into(),
            failures: VecDeque::new(),
            last_shutdown_step: None,
            events: VecDeque::new(),
            event_next: 0,
            frame: None,
            frame_size: (0, 0),
            frame_pixels: Vec::new(),
            frame_time: Instant::now(),
            frame_id: 0,
            text_queue: VecDeque::new(),
            upload: None,
            media_name: None,
            remote: None,
            remote_stats: None,
            tools_iso: PathBuf::new(),
            save_dir: None,
            disc_change: None,
            file_put: None,
            jobs: false,
            mouse_relative: false,
        }
    }
    fn pending_text_bytes(&self) -> usize {
        self.text_queue
            .iter()
            .map(|pending| pending.text.len() - pending.offset)
            .sum()
    }
    fn queue_text(&mut self, client: usize, text: String) -> Result<(), String> {
        if !text
            .bytes()
            .all(|b| matches!(b, b'\t' | b'\n' | b'\r' | b' '..=b'~'))
        {
            return Err("type supports printable US ASCII, tab and newline only".into());
        }
        if text.len() > TEXT_QUEUE_LIMIT - self.pending_text_bytes() {
            return Err(format!(
                "type queue is full (limit {TEXT_QUEUE_LIMIT} bytes)"
            ));
        }
        if !text.is_empty() {
            self.text_queue.push_back(PendingText {
                client,
                text,
                offset: 0,
            });
        }
        Ok(())
    }
    fn cancel_text(&mut self, machine: &Machine, client: Option<usize>, reason: &str) {
        let before = self.pending_text_bytes();
        self.text_queue
            .retain(|pending| client.is_some_and(|id| pending.client != id));
        let cancelled = before - self.pending_text_bytes();
        if cancelled != 0 {
            self.event(
                machine,
                "input-cancelled",
                &format!("{cancelled} text bytes: {reason}"),
            );
        }
    }
    fn deliver_text(
        &mut self,
        machine: &mut Machine,
        record: Option<&fs::File>,
    ) -> Result<(), String> {
        if self.text_queue.is_empty()
            || self
                .clients
                .values()
                .any(|c| !c.session.held_keys.is_empty())
            || !machine.keyboard_ready_for_text()
        {
            return Ok(());
        }
        let pending = self.text_queue.front_mut().unwrap();
        let ch = &pending.text[pending.offset..pending.offset + 1];
        // Record delivery, not admission. Replay therefore sees the same device
        // state at the same guest step, including pauses and queue backpressure.
        if record.is_some() {
            record_line(
                record,
                &format!(
                    "{{\"step\":{},\"cmd\":\"type\",\"text\":\"{}\"}}",
                    machine.step_count(),
                    json_escape(ch)
                ),
            )?;
        }
        machine.inject_ascii(ch.as_bytes());
        pending.offset += 1;
        if pending.offset == pending.text.len() {
            self.text_queue.pop_front();
        }
        Ok(())
    }
    fn event(&mut self, machine: &Machine, kind: &str, message: &str) {
        self.event_at(machine.step_count(), kind, message);
    }
    fn event_at(&mut self, step: u64, kind: &str, message: &str) {
        let seq = self.event_next;
        self.event_next += 1;
        self.events.push_back((
            seq,
            format!(
                "{{\"seq\":{seq},\"step\":{},\"kind\":\"{}\",\"message\":\"{}\"}}",
                step,
                json_escape(kind),
                json_escape(message)
            ),
        ));
        if self.events.len() > 256 {
            self.events.pop_front();
        }
    }
    fn collect_bus_warnings(&mut self, machine: &mut Machine) {
        while let Some(warning) = machine.take_bus_warning() {
            self.event_at(
                warning.step,
                "unmapped-bus",
                &format!(
                    "{} {} address={:#x} value={:#04x} page={:#x} count={} instruction={} instruction_count={}{}",
                    warning.space.name(),
                    if warning.write {
                        "write ignored"
                    } else {
                        "floating read"
                    },
                    warning.address,
                    warning.value,
                    warning.address & !4095,
                    warning.count,
                    warning.instruction.map_or_else(|| "none".into(), |pc| format!("{pc:#x}")),
                    warning.instruction_count,
                    if warning.count == r86::machine::BUS_PAGE_LOG_LIMIT
                        || warning.instruction_count == r86::machine::BUS_PAGE_LOG_LIMIT {
                        "; further logs muted by page limit"
                    } else {
                        ""
                    }
                ),
            );
        }
    }
    fn collect_cpu_shutdown(&mut self, machine: &Machine) {
        let Some(shutdown) = machine.last_cpu_shutdown() else {
            return;
        };
        if self.last_shutdown_step == Some(shutdown.step) {
            return;
        }
        self.last_shutdown_step = Some(shutdown.step);
        self.event_at(
            shutdown.step,
            "cpu-shutdown",
            &format!("{:?}; board reset", shutdown.error),
        );
        // Record the pre-reset CPU, not the already rebooted machine. A CPU
        // shutdown resets the board; it does not stop the WS execution job.
        self.failures.push_back(cpu_shutdown_json(shutdown));
        if self.failures.len() > 8 {
            self.failures.pop_front();
        }
    }
    fn collect_undefined_opcodes(&mut self, machine: &mut Machine) {
        while let Some(record) = machine.take_undefined_opcode() {
            self.event_at(record.step, "undefined-opcode", &record.to_string());
        }
    }
    fn state(&self, machine: &Machine) -> String {
        #[cfg(debug_assertions)]
        let profile = format!(",\"profile_active\":{}", self.profile.is_some());
        #[cfg(not(debug_assertions))]
        let profile = "";
        format!(
            "{{\"type\":\"execution\",\"ok\":true,\"step\":{},\"running\":{},\"busy\":{},\"stop\":{},\"pending_text_bytes\":{}{profile}}}",
            machine.step_count(),
            self.running,
            self.job.is_some(),
            self.last_stop,
            self.pending_text_bytes()
        )
    }
    fn snapshot(&self, machine: &Machine) -> String {
        let serial = machine.serial_output();
        format!(
            "{{\"status\":{},\"execution\":{},\"cpu_dump\":\"{}\",\"vga_dump\":\"{}\",\"text\":\"{}\",\"serial_hex\":\"{}\",\"trace\":\"{}\",\"jit\":\"{}\",\"bus\":{},\"undefined_opcodes\":{},\"cpu_shutdown\":{}}}",
            status_json(machine, true),
            self.state(machine),
            json_escape(&machine.cpu_dump()),
            json_escape(&machine.vga().register_report()),
            json_escape(&machine.text_snapshot()),
            hex_encode(&serial[serial.len().saturating_sub(16384)..]),
            json_escape(&machine.trace_report()),
            json_escape(&machine.jit_report()),
            bus_diagnostics_json(machine),
            undefined_opcodes_json(machine),
            machine
                .last_cpu_shutdown()
                .map(cpu_shutdown_json)
                .unwrap_or_else(|| "null".into()),
        )
    }
    fn stop(&mut self, machine: &mut Machine, stop: String, failure: bool) {
        self.running = false;
        self.cancel_text(machine, None, "execution stopped");
        self.last_stop = stop;
        self.event(
            machine,
            if failure { "crash" } else { "stop" },
            &self.last_stop.clone(),
        );
        if failure {
            let snapshot = self.snapshot(machine);
            self.failures.push_back(snapshot);
            if self.failures.len() > 8 {
                self.failures.pop_front();
            }
        }
    }
    fn failure(&mut self, machine: &mut Machine, error: &str) {
        self.stop(
            machine,
            format!(
                "{{\"kind\":\"error\",\"message\":\"{}\"}}",
                json_escape(error)
            ),
            true,
        );
    }
    fn reply(&mut self, id: usize, reply: Reply) {
        // One outstanding request per worker. No VM thread waits for TCP output.
        if let Some(client) = self.clients.get(&id) {
            let _ = client.reply.try_send(reply);
        }
    }
    fn buttons(&self) -> Ps2ButtonState {
        self.clients
            .values()
            .fold(Ps2ButtonState::default(), |mut b, c| {
                b.left |= c.session.mouse_buttons.left;
                b.right |= c.session.mouse_buttons.right;
                b.middle |= c.session.mouse_buttons.middle;
                b
            })
    }
    fn key(
        &mut self,
        machine: &mut Machine,
        id: usize,
        name: &str,
        down: bool,
    ) -> Result<(), String> {
        let key = parse_named_key(name)?;
        let before = self
            .clients
            .values()
            .any(|c| c.session.held_keys.iter().any(|(k, _)| *k == key));
        let session = &mut self.clients.get_mut(&id).unwrap().session;
        let repeat = down && session.held_keys.iter().any(|(k, _)| *k == key);
        if down {
            if !session.held_keys.iter().any(|(k, _)| *k == key) {
                session.held_keys.push((key, name.into()));
            }
        } else {
            session.held_keys.retain(|(k, _)| *k != key);
        }
        let after = self
            .clients
            .values()
            .any(|c| c.session.held_keys.iter().any(|(k, _)| *k == key));
        if before != after || repeat {
            inject_input_key(machine, key, after);
            self.clients
                .get_mut(&id)
                .unwrap()
                .session
                .record_line(&format!(
                    "{{\"step\":{},\"cmd\":\"{}\",\"key\":\"{}\"}}",
                    machine.step_count(),
                    if after { "keydown" } else { "keyup" },
                    json_escape(name)
                ))?;
        }
        Ok(())
    }
    fn button(
        &mut self,
        machine: &mut Machine,
        id: usize,
        name: &str,
        down: bool,
    ) -> Result<(), String> {
        let before = self.buttons();
        set_mouse_button(
            &mut self.clients.get_mut(&id).unwrap().session.mouse_buttons,
            name,
            down,
        )?;
        let after = self.buttons();
        if before != after {
            machine.inject_mouse(0, 0, after);
            self.clients
                .get_mut(&id)
                .unwrap()
                .session
                .record_line(&format!(
                    "{{\"step\":{},\"cmd\":\"mouse-button\",\"button\":\"{}\",\"down\":{down}}}",
                    machine.step_count(),
                    json_escape(name)
                ))?;
        }
        Ok(())
    }
    fn tablet(
        &mut self,
        machine: &mut Machine,
        id: usize,
        x: u16,
        y: u16,
        buttons: u8,
        wheel: i8,
    ) -> Result<(), String> {
        let combined = self
            .clients
            .iter()
            .filter(|(other, _)| **other != id)
            .fold(buttons, |mask, (_, client)| {
                mask | client.session.tablet_buttons
            });
        machine.inject_usb_tablet(x, y, combined, wheel)?;
        self.tablet_position = (x, y);
        let session = &mut self.clients.get_mut(&id).unwrap().session;
        session.tablet_buttons = buttons;
        session.record_line(&format!(
            "{{\"step\":{},\"cmd\":\"usb-tablet\",\"x\":{x},\"y\":{y},\"buttons\":{combined},\"wheel\":{wheel}}}", machine.step_count()
        ))
    }
    fn release_input(&mut self, machine: &mut Machine, id: usize) -> Result<(), String> {
        let Some(client) = self.clients.get(&id) else {
            return Ok(());
        };
        let keys = client.session.held_keys.clone();
        if client.session.tablet_buttons != 0 {
            let (x, y) = self.tablet_position;
            self.tablet(machine, id, x, y, 0, 0)?;
        }
        for (_, name) in keys {
            self.key(machine, id, &name, false)?;
        }
        for name in ["left", "right", "middle"] {
            self.button(machine, id, name, false)?;
        }
        Ok(())
    }
    /// Clients send absolute `pointer` input while mouse_absolute is true and
    /// capture the mouse for relative motion otherwise.
    fn mouse_json(&self, machine: &Machine) -> String {
        let (mode, absolute) = match self.mouse_relative {
            true => ("relative", false),
            false => ("auto", machine.guest_pointer_active()),
        };
        format!("\"mouse_mode\":\"{mode}\",\"mouse_absolute\":{absolute}")
    }

    /// The guest tool's display state: whether it takes requests, the last
    /// display-mode result, and with `modes` the modes the guest offers.
    fn display_json(machine: &Machine, modes: bool) -> String {
        let result = machine
            .guest_display_result()
            .map_or("null".to_string(), |r| {
                let text = [
                    "switched",
                    "restart",
                    "unavailable",
                    "failed",
                    "added",
                    "listed",
                    "fixed",
                ]
                .get(usize::from(r.result))
                .unwrap_or(&"failed");
                format!(
                    "{{\"id\":{},\"width\":{},\"height\":{},\"bits\":{},\"result\":\"{text}\"}}",
                    r.id, r.mode.0, r.mode.1, r.mode.2
                )
            });
        let mut json = format!(
            "\"guest_tools\":{},\"display_result\":{result}",
            machine.guest_tools_active()
        );
        if modes {
            let list: Vec<String> = machine
                .guest_display_modes()
                .iter()
                .map(|(w, h, bits)| format!("[{w},{h},{bits}]"))
                .collect();
            json.push_str(&format!(",\"modes\":[{}]", list.join(",")));
        }
        json
    }
    fn cancel_job(&mut self, machine: &Machine, reason: &str) {
        if let Some(job) = self.job.take() {
            self.reply(
                job.client,
                Reply::text(error_json(machine.step_count(), reason)),
            );
        }
    }
    fn command(
        &mut self,
        machine: &mut Machine,
        id: usize,
        message: &str,
    ) -> Result<Option<Reply>, String> {
        let cmd = json_string(message, "cmd")?.ok_or("missing cmd")?;
        if Job::is_command(&cmd) {
            if !self.jobs {
                return Err(format!("{cmd} is not available on this device"));
            }
            if self.running || self.job.is_some() {
                return Err("execution is busy; pause before stepping or waiting".into());
            }
            self.job = Some(Job::new(
                id,
                &cmd,
                message,
                machine,
                &self.clients[&id].session,
            )?);
            return Ok(None);
        }
        let text = match cmd.as_str() {
            "hello" => {
                let mut hello = self.clients[&id].session.hello(machine);
                hello.pop();
                format!(
                    "{hello},\"client_id\":{id},\"tools\":{},\"execution\":{}}}",
                    self.tools_iso.is_file(),
                    self.state(machine)
                )
            }

            "resume" => {
                if self.job.is_some() {
                    return Err("execution is busy; pause first".into());
                }
                if machine.powered_off() {
                    return Err("guest is powered off; reset to start it".into());
                }
                self.running = true;
                self.last_stop = "null".into();
                self.event(machine, "resume", "continuous execution");
                self.state(machine)
            }
            "pause" => {
                self.running = false;
                self.cancel_job(machine, "cancelled by pause");
                if let Err(error) = machine.flush_disks() {
                    self.failure(machine, &error);
                    return Err(error);
                }
                self.event(machine, "pause", "execution paused");
                self.state(machine)
            }
            "reset" => {
                self.cancel_file_put(machine);
                self.running = false;
                self.cancel_job(machine, "cancelled by reset");
                self.cancel_text(machine, None, "reset");
                for client in self.clients.keys().copied().collect::<Vec<_>>() {
                    self.release_input(machine, client)?;
                }
                if let Err(error) = machine.reboot() {
                    self.failure(machine, &error);
                    return Err(error);
                }

                self.last_stop = "null".into();
                self.clients
                    .get_mut(&id)
                    .unwrap()
                    .session
                    .record_line(&format!(
                        "{{\"step\":{},\"cmd\":\"reset\"}}",
                        machine.step_count()
                    ))?;
                self.event(machine, "reset", "guest reset; paused");
                self.state(machine)
            }
            "type" => {
                if machine.powered_off() {
                    return Err("guest is powered off; reset to start it".into());
                }
                let text = json_string(message, "text")?.ok_or("type missing text")?;
                let bytes = text.len();
                self.queue_text(id, text)?;
                format!(
                    "{{\"type\":\"ack\",\"ok\":true,\"cmd\":\"type\",\"step\":{},\"queued_bytes\":{bytes},\"pending_text_bytes\":{}}}",
                    machine.step_count(),
                    self.pending_text_bytes()
                )
            }
            "keydown" | "keyup" => {
                let name = json_string(message, "key")?.ok_or("key event missing key")?;
                self.key(machine, id, &name, cmd == "keydown")?;
                format!(
                    "{{\"type\":\"ack\",\"ok\":true,\"cmd\":\"{cmd}\",\"key\":\"{}\",\"step\":{},\"applied_step\":{}}}",
                    json_escape(&name),
                    machine.step_count(),
                    machine.step_count()
                )
            }
            "mouse-button" => {
                let name = json_string(message, "button")?.ok_or("mouse-button missing button")?;
                let down = json_bool(message, "down")?.unwrap_or(false);
                self.button(machine, id, &name, down)?;
                format!(
                    "{{\"type\":\"ack\",\"ok\":true,\"cmd\":\"mouse-button\",\"button\":\"{}\",\"down\":{down},\"step\":{},\"applied_step\":{}}}",
                    json_escape(&name),
                    machine.step_count(),
                    machine.step_count()
                )
            }
            "usb-tablet" => {
                let (x, y, buttons, wheel) = parse_usb_tablet(message)?;
                self.tablet(machine, id, x, y, buttons, wheel)?;
                format!(
                    "{{\"type\":\"ack\",\"ok\":true,\"cmd\":\"usb-tablet\",\"step\":{},\"applied_step\":{}}}",
                    machine.step_count(),
                    machine.step_count()
                )
            }
            "pointer" => {
                let (x, y, buttons, wheel) = parse_pointer(message)?;
                machine.inject_pointer(x, y, buttons, wheel)?;
                self.clients.get_mut(&id).unwrap().session.record_line(&format!(
                    "{{\"step\":{},\"cmd\":\"pointer\",\"x\":{x},\"y\":{y},\"buttons\":{buttons},\"wheel\":{wheel}}}",
                    machine.step_count()
                ))?;
                format!(
                    "{{\"type\":\"ack\",\"ok\":true,\"cmd\":\"pointer\",\"step\":{},\"applied_step\":{},\"guest_pointer_active\":{}}}",
                    machine.step_count(),
                    machine.step_count(),
                    machine.guest_pointer_active()
                )
            }
            "mouse-mode" => {
                match json_string(message, "mode")?.as_deref() {
                    None => {}
                    Some("auto") => self.mouse_relative = false,
                    Some("relative") => self.mouse_relative = true,
                    Some(other) => return Err(format!("mouse mode {other}: use auto or relative")),
                }
                format!(
                    "{{\"type\":\"mouse-mode\",\"ok\":true,{}}}",
                    self.mouse_json(machine)
                )
            }
            "mouse-move" => {
                let dx = clamp_i64_to_i16(json_i64(message, "dx")?.unwrap_or(0));
                let dy = clamp_i64_to_i16(json_i64(message, "dy")?.unwrap_or(0));
                machine.inject_mouse(dx, dy, self.buttons());
                self.clients
                    .get_mut(&id)
                    .unwrap()
                    .session
                    .record_line(&format!(
                        "{{\"step\":{},\"cmd\":\"mouse-move\",\"dx\":{dx},\"dy\":{dy}}}",
                        machine.step_count()
                    ))?;
                format!(
                    "{{\"type\":\"ack\",\"ok\":true,\"cmd\":\"mouse-move\",\"dx\":{dx},\"dy\":{dy},\"step\":{},\"applied_step\":{}}}",
                    machine.step_count(),
                    machine.step_count()
                )
            }
            "release-input" => {
                self.cancel_text(machine, Some(id), "release-input");
                self.release_input(machine, id)?;
                self.state(machine)
            }
            "status" => {
                let mut json = status_json(machine, true);
                json.pop();
                format!(
                    "{json},{},{},\"execution\":{}}}",
                    self.mouse_json(machine),
                    Self::display_json(machine, false),
                    self.state(machine)
                )
            }
            "display-mode" => {
                if let Some((width, height, bits)) = parse_display_mode(message)? {
                    let add = json_bool(message, "add")?.unwrap_or(false);
                    machine.request_display_mode(width, height, bits, add)?;
                    self.clients.get_mut(&id).unwrap().session.record_line(&format!(
                        "{{\"step\":{},\"cmd\":\"display-mode\",\"width\":{width},\"height\":{height},\"bits\":{bits},\"add\":{add}}}",
                        machine.step_count()
                    ))?;
                }
                format!(
                    "{{\"type\":\"display-mode\",\"ok\":true,\"step\":{},{}}}",
                    machine.step_count(),
                    Self::display_json(machine, true)
                )
            }
            #[cfg(debug_assertions)]
            "profile-start" => {
                if self.profile.is_some() {
                    return Err("profiling is already active".into());
                }
                self.profile = Some(Profile::start(machine));
                format!(
                    "{{\"type\":\"profile\",\"ok\":true,\"step\":{},\"active\":true}}",
                    machine.step_count()
                )
            }
            #[cfg(debug_assertions)]
            "profile-stop" => {
                let profile = self.profile.take().ok_or("profiling is not active")?;
                let markdown = profile.finish(machine);
                format!(
                    "{{\"type\":\"profile\",\"ok\":true,\"step\":{},\"active\":false,\"markdown\":\"{}\"}}",
                    machine.step_count(),
                    json_escape(&markdown)
                )
            }
            "diagnostics" => {
                let current = self.snapshot(machine);
                format!(
                    "{{\"type\":\"diagnostics\",\"ok\":true,\"step\":{},\"current\":{},\"failures\":[{}]}}",
                    machine.step_count(),
                    current,
                    self.failures.iter().cloned().collect::<Vec<_>>().join(",")
                )
            }
            "logs" => {
                let serial = machine.serial_output();
                let total = machine.serial_end();
                let first = total - serial.len() as u64;
                let from = json_u64(message, "serial_from")?
                    .unwrap_or(0)
                    .clamp(first, total);
                let limit = json_u64(message, "limit")?.unwrap_or(8192).clamp(1, 65536);
                let end = from.saturating_add(limit).min(total);
                let after = json_u64(message, "event_from")?.unwrap_or(0);
                let events = self
                    .events
                    .iter()
                    .filter(|(seq, _)| *seq >= after)
                    .map(|(_, s)| s.as_str())
                    .collect::<Vec<_>>()
                    .join(",");
                format!(
                    "{{\"type\":\"logs\",\"ok\":true,\"step\":{},\"serial_from\":{from},\"serial_next\":{end},\"serial_len\":{},\"serial_hex\":\"{}\",\"event_first\":{},\"event_next\":{},\"events\":[{events}]}}",
                    machine.step_count(),
                    total,
                    hex_encode(&serial[(from - first) as usize..(end - first) as usize]),
                    self.events.front().map_or(self.event_next, |(n, _)| *n),
                    self.event_next
                )
            }
            "memory" => {
                let address =
                    memory_integer(message, "address")?.ok_or("memory requires address")?;
                let linear = json_bool(message, "linear")?.unwrap_or(false);
                let length = memory_integer(message, "length")?.unwrap_or(256);
                let length = usize::try_from(length).map_err(|_| "memory length exceeds 65536")?;
                let bytes = machine.read_memory(address, length, linear)?;
                format!(
                    "{{\"type\":\"memory\",\"ok\":true,\"step\":{},\"address\":{address},\"linear\":{linear},\"hex\":\"{}\"}}",
                    machine.step_count(),
                    hex_encode(&bytes)
                )
            }
            "memory-write" => {
                let (address, linear, bytes) = parse_memory_write(message)?;
                machine.write_memory(address, &bytes, linear)?;
                self.clients.get_mut(&id).unwrap().session.record_line(&format!(
                    "{{\"step\":{},\"cmd\":\"memory-write\",\"address\":{address},\"linear\":{linear},\"hex\":\"{}\"}}",
                    machine.step_count(), hex_encode(&bytes)
                ))?;
                format!(
                    "{{\"type\":\"ack\",\"ok\":true,\"cmd\":\"memory-write\",\"step\":{},\"applied_step\":{},\"address\":{address},\"linear\":{linear},\"bytes\":{}}}",
                    machine.step_count(),
                    machine.step_count(),
                    bytes.len()
                )
            }
            "media" | "media-begin" | "media-file" | "media-dir" | "media-cancel"
            | "media-insert" | "media-eject" | "media-remote" | "media-tools" => {
                self.media(machine, id, &cmd, message)?
            }
            "power-button" => {
                self.shutdown_boot = Some(machine.reset_count());
                machine.press_power_button();
                self.clients
                    .get_mut(&id)
                    .unwrap()
                    .session
                    .record_line(&format!(
                        "{{\"step\":{},\"cmd\":\"power-button\"}}",
                        machine.step_count()
                    ))?;
                format!(
                    "{{\"type\":\"ack\",\"ok\":true,\"cmd\":\"power-button\",\"step\":{},\"applied_step\":{}}}",
                    machine.step_count(),
                    machine.step_count()
                )
            }
            "power-on" => {
                self.power_on(machine)?;
                self.clients
                    .get_mut(&id)
                    .unwrap()
                    .session
                    .record_line(&format!(
                        "{{\"step\":{},\"cmd\":\"power-on\"}}",
                        machine.step_count()
                    ))?;
                self.state(machine)
            }
            "power-off" => {
                self.power_off(machine)?;
                self.shutdown_boot = Some(machine.reset_count());
                self.clients
                    .get_mut(&id)
                    .unwrap()
                    .session
                    .record_line(&format!(
                        "{{\"step\":{},\"cmd\":\"power-off\"}}",
                        machine.step_count()
                    ))?;
                self.state(machine)
            }
            "files-drives" | "files-list" | "files-get" | "files-put" | "files-mkdir"
            | "files-delete" | "files-rename" => {
                return self.files(machine, id, &cmd, message).map(Some);
            }
            "frame" => {
                let since = json_u64(message, "since")?;
                self.sample_frame(machine, Instant::now());
                let changed = since != Some(self.frame_id);
                return Ok(Some(Reply {
                    text: format!(
                        "{{\"type\":\"frame\",\"ok\":true,\"step\":{},\"generation\":{},\"changed\":{changed}}}",
                        machine.step_count(),
                        self.frame_id
                    ),
                    binary: if changed { self.frame.clone() } else { None },
                    close: false,
                    unsolicited: false,
                }));
            }
            _ => {
                let mut reply = Reply::default();
                reply.close = !self
                    .clients
                    .get_mut(&id)
                    .unwrap()
                    .session
                    .handle_text(&mut reply, machine, &cmd, message)?;
                return Ok(Some(reply));
            }
        };
        Ok(Some(Reply::text(text)))
    }
}

impl Service {
    /// Records what one guest slice did: bus warnings, CPU shutdowns, guest
    /// resets and stops (power-off, crashes, emulator errors).
    fn after_run(
        &mut self,
        machine: &mut Machine,
        result: &Result<r86::machine::RunReport, String>,
        reset_count: u64,
    ) {
        self.check_remote(machine);
        self.collect_bus_warnings(machine);
        self.collect_undefined_opcodes(machine);
        self.collect_cpu_shutdown(machine);
        match result {
            Ok(report) => {
                if machine.reset_count() != reset_count {
                    self.cancel_text(machine, None, "guest reset");

                    self.event(machine, "reset", "guest requested reset");
                }
                if let Some(stop) = &report.stop
                    && !matches!(stop, GuestStepStatus::Halted)
                {
                    let failure = matches!(stop, GuestStepStatus::Stopped { .. });
                    self.stop(machine, stop_json(&report.stop), failure);
                }
            }
            Err(error) => self.stop(
                machine,
                format!(
                    "{{\"kind\":\"error\",\"message\":\"{}\"}}",
                    json_escape(error)
                ),
                true,
            ),
        }
    }

    fn sample_frame(&mut self, machine: &Machine, now: Instant) {
        if self.frame.is_some() && now.duration_since(self.frame_time) < Duration::from_millis(50) {
            return;
        }
        self.frame_time = now;
        let vga = machine.vga();
        let info = vga.mode_info();
        let size = (u32::from(info.width), u32::from(info.height));
        self.frame_pixels
            .resize(size.0 as usize * size.1 as usize * 4, 0);
        vga.render_rgba(&mut self.frame_pixels)
            .expect("sized remote RGBA buffer");
        if self.frame_size == size
            && let Some(old) = &self.frame
            && old[ws::FRAME_HEADER_LEN..] == self.frame_pixels
        {
            return;
        }
        self.frame_size = size;
        let header = ws::rgba_frame_header(machine.step_count(), size.0, size.1, size.0 * 4);
        if let Some(bytes) = self.frame.as_mut().and_then(Arc::get_mut)
            && bytes.len() == ws::FRAME_HEADER_LEN + self.frame_pixels.len()
        {
            let (old_header, pixels) = bytes.split_at_mut(ws::FRAME_HEADER_LEN);
            old_header.copy_from_slice(&header);
            pixels.copy_from_slice(&self.frame_pixels);
        } else {
            self.frame = Some(
                header
                    .into_iter()
                    .chain(self.frame_pixels.iter().copied())
                    .collect(),
            );
        }
        self.frame_id += 1;
    }

    fn retire_remote(&mut self, reason: &str) {
        if let Some(remote) = self.remote.take() {
            remote.disconnect(reason);
            self.remote_stats = Some(remote.stats());
        }
    }

    fn check_remote(&mut self, machine: &mut Machine) {
        if let Some(remote) = &self.remote
            && let Some(error) = remote.error()
        {
            machine.disconnect_cdrom(remote);
            self.retire_remote(&error);
            self.disc_change = Some(None);
            self.media_name = None;
            self.event(machine, "media", &format!("disc ejected: {error}"));
        }
    }

    /// Virtual media: status, uploads, insert and eject (see script/ws_cli.py).
    fn media(
        &mut self,
        machine: &mut Machine,
        id: usize,
        cmd: &str,
        message: &str,
    ) -> Result<String, String> {
        let mine = self
            .upload
            .as_ref()
            .is_some_and(|upload| upload.owner == id);
        match cmd {
            "media" => {}
            "media-remote" => {
                let size = json_u64(message, "size")?.ok_or("media-remote missing size")?;
                let name = json_string(message, "name")?.unwrap_or_default();
                let client = &self.clients[&id];
                let binding = client.remote.clone();
                let mut slot = binding.lock().unwrap();
                if slot.closed || slot.disc.is_some() {
                    return Err(
                        "Use a new dedicated connection for each remote CD insertion.".into(),
                    );
                }
                let output = Arc::downgrade(&client.reply);
                let remote = RemoteCd::new(size, move |request| {
                    let reply = Reply {
                        text: format!(
                            "{{\"type\":\"media-read\",\"id\":{},\"offset\":{},\"length\":{}}}",
                            request.id, request.offset, request.length
                        ),
                        unsolicited: true,
                        ..Reply::default()
                    };
                    output
                        .upgrade()
                        .ok_or("Remote CD connection closed")?
                        .try_send(reply)
                        .map_err(|e| format!("Remote CD request failed: {e}"))
                })?;
                machine.change_remote_cdrom(remote.clone())?;
                self.retire_remote("Remote CD replaced");
                slot.disc = Some(remote.clone());
                self.remote = Some(remote);
                self.remote_stats = None;
                self.disc_change = Some(None);
                self.media_name = Some(name.clone());
                self.media_event(machine, id, cmd, &name, size as usize)?;
            }
            "media-tools" => {
                let file = fs::File::open(&self.tools_iso).map_err(|e| {
                    format!("Cannot open r86 tools at {}: {e}", self.tools_iso.display())
                })?;
                let bytes = file.metadata().map_err(|e| e.to_string())?.len() as usize;
                machine.change_file_cdrom(file)?;
                self.retire_remote("Remote CD replaced by r86 tools");
                self.disc_change = Some(Some(self.tools_iso.clone()));
                self.media_name = Some("r86 tools".into());
                self.media_event(machine, id, cmd, "r86 tools", bytes)?;
            }
            "media-begin" => {
                if self.upload.is_some() && !mine {
                    return Err("Another client is uploading media.".into());
                }
                let name = json_string(message, "name")?.unwrap_or_default();
                self.upload = Some(match json_string(message, "kind")?.as_deref() {
                    Some("iso") => {
                        let size = json_u64(message, "size")?.ok_or("media-begin missing size")?;
                        Upload::iso(id, &name, size, self.save_dir.as_deref())?
                    }
                    Some("files") => Upload::files(id, &name),
                    _ => return Err("media-begin kind must be iso or files".into()),
                });
            }
            "media-file" | "media-dir" => {
                let upload = self
                    .upload
                    .as_mut()
                    .filter(|_| mine)
                    .ok_or("No media upload in progress.")?;
                let path = json_string(message, "path")?.ok_or("missing path")?;
                if cmd == "media-dir" {
                    upload.add_dir(&path)?;
                } else {
                    let size = json_u64(message, "size")?.ok_or("media-file missing size")?;
                    upload.begin_file(&path, size)?;
                }
            }
            "media-cancel" => {
                if mine {
                    self.upload = None;
                }
            }
            "media-insert" => {
                if !mine {
                    return Err("No media upload in progress.".into());
                }
                // Check first so a refused change keeps the upload for a retry.
                machine.cdrom_change_allowed()?;
                let upload = self.upload.take().unwrap();
                let name = upload.name.clone();
                let (bytes, path) = match upload.finish(self.save_dir.as_deref())? {
                    Image::Bytes(data) => {
                        let bytes = data.len();
                        machine.change_cdrom(data)?;
                        (bytes, None)
                    }
                    Image::File(file, path) => {
                        let bytes = file.metadata().map_or(0, |m| m.len() as usize);
                        machine.change_file_cdrom(file)?;
                        (bytes, Some(path))
                    }
                };
                self.retire_remote("Remote CD replaced by uploaded media");
                self.disc_change = Some(path);
                self.media_name = Some(name.clone());
                self.media_event(machine, id, "media-insert", &name, bytes)?;
            }
            "media-eject" => {
                machine.change_cdrom(Vec::new())?;
                self.retire_remote("Remote CD ejected");
                self.disc_change = Some(None);
                self.media_name = None;
                self.media_event(machine, id, "media-eject", "", 0)?;
            }
            _ => unreachable!("dispatched media command"),
        }
        Ok(self.media_json(machine, id))
    }

    /// Files on the powered-off VM's hard disk (see script/ws_cli.py).
    fn files(
        &mut self,
        machine: &mut Machine,
        id: usize,
        cmd: &str,
        message: &str,
    ) -> Result<Reply, String> {
        if !machine.powered_off() {
            return Err("Power the VM off to change its disk; a running guest caches it.".into());
        }
        let disk = machine.hdd_mut().ok_or("This VM has no hard disk.")?;
        let path = json_string(message, "path")?.unwrap_or_default();
        let ack = |extra: &str| Reply::text(format!("{{\"type\":\"{cmd}\",\"ok\":true{extra}}}"));
        Ok(match cmd {
            "files-drives" => ack(&format!(",\"drives\":{}", disk_files::drives(disk))),
            "files-list" => ack(&format!(
                ",\"path\":\"{}\",\"items\":{}",
                json_escape(&path),
                disk_files::list(disk, &path)?
            )),
            "files-get" => {
                let data = disk_files::read(disk, &path)?;
                let mut reply = ack(&format!(",\"size\":{},\"binary\":true", data.len()));
                reply.binary = Some(data.into());
                reply
            }
            "files-put" => {
                let size = json_u64(message, "size")?.ok_or("files-put missing size")?;
                if size > MEDIA_LIMIT {
                    return Err(format!("Files are limited to {} MiB.", MEDIA_LIMIT >> 20));
                }
                if self.file_put.as_ref().is_some_and(|put| put.owner != id) {
                    return Err("Another client is uploading a file.".into());
                }
                // A replaced copy of this client leaves no partial file.
                if let Some(old) = self.file_put.take() {
                    let _ = disk_files::delete(disk, &old.path);
                }
                // Each chunk is appended as it arrives; the file is never held
                // whole in host memory (the handheld has little).
                disk_files::create(disk, &path, size)?;
                if size == 0 {
                    disk.flush().map_err(|err| err.to_string())?;
                    return Ok(Reply::text(
                        "{\"type\":\"files-data\",\"ok\":true,\"received\":0,\"saved\":true}"
                            .into(),
                    ));
                }
                let size = size as usize;
                self.file_put = Some(FilePut {
                    owner: id,
                    path,
                    size,
                    received: 0,
                });
                ack("")
            }
            "files-mkdir" => {
                disk_files::mkdir(disk, &path)?;
                ack("")
            }
            "files-delete" => {
                disk_files::delete(disk, &path)?;
                ack("")
            }
            "files-rename" => {
                let to = json_string(message, "to")?.ok_or("files-rename missing to")?;
                disk_files::rename(disk, &path, &to)?;
                ack("")
            }
            _ => unreachable!("dispatched files command"),
        })
    }

    /// Appends one chunk of upload data to the file on the guest disk.
    fn file_data(&mut self, machine: &mut Machine, data: &[u8]) -> Result<String, String> {
        let mut put = self.file_put.take().unwrap();
        if !machine.powered_off() {
            return Err("The VM was powered on; the file was not saved.".into());
        }
        let disk = machine.hdd_mut().ok_or("This VM has no hard disk.")?;
        put.received += data.len();
        let received = put.received;
        let written = if received > put.size {
            Err("More data than the announced file size.".to_string())
        } else {
            disk_files::append(disk, &put.path, data)
        };
        if let Err(error) = written {
            let _ = disk_files::delete(disk, &put.path);
            return Err(error);
        }
        if received < put.size {
            self.file_put = Some(put);
            return Ok(format!(
                "{{\"type\":\"files-data\",\"ok\":true,\"received\":{received}}}"
            ));
        }
        disk.flush().map_err(|err| err.to_string())?;
        Ok(format!(
            "{{\"type\":\"files-data\",\"ok\":true,\"received\":{received},\"saved\":true}}"
        ))
    }

    // A restart or session close can precede the socket's Disconnect event.
    fn cancel_file_put(&mut self, machine: &mut Machine) {
        if let Some(put) = self.file_put.take()
            && machine.powered_off()
            && let Some(disk) = machine.hdd_mut()
        {
            let _ = disk_files::delete(disk, &put.path);
        }
    }

    fn power_on(&mut self, machine: &mut Machine) -> Result<(), String> {
        if !machine.powered_off() {
            return Err("The VM is already on.".into());
        }
        self.cancel_file_put(machine);
        machine.reboot()?;

        self.last_stop = "null".into();
        self.running = true;
        self.event(machine, "power-on", "powered on");
        Ok(())
    }

    fn power_off(&mut self, machine: &mut Machine) -> Result<(), String> {
        if machine.powered_off() {
            return Err("The VM is already off.".into());
        }
        self.running = false;
        self.cancel_job(machine, "cancelled by power-off");
        for client in self.clients.keys().copied().collect::<Vec<_>>() {
            self.release_input(machine, client)?;
        }
        if let Err(error) = machine.power_off() {
            self.failure(machine, &error);
            return Err(error);
        }
        self.stop(machine, "{\"kind\":\"powered-off\"}".into(), false);
        self.event(machine, "power-off", "powered off by the host");
        Ok(())
    }

    fn media_data(&mut self, id: usize, data: &[u8]) -> Result<String, String> {
        let upload = self
            .upload
            .as_mut()
            .filter(|upload| upload.owner == id)
            .ok_or("No media upload in progress.")?;
        upload.write(data)?;
        Ok(format!(
            "{{\"type\":\"media-data\",\"ok\":true,\"received\":{}}}",
            upload.progress().0
        ))
    }

    // Replay cannot recreate an inserted image, so it stops at this record.
    fn media_event(
        &mut self,
        machine: &Machine,
        id: usize,
        cmd: &str,
        name: &str,
        bytes: usize,
    ) -> Result<(), String> {
        let step = machine.step_count();
        self.clients
            .get_mut(&id)
            .unwrap()
            .session
            .record_line(&format!(
                "{{\"step\":{step},\"cmd\":\"{cmd}\",\"name\":\"{}\",\"bytes\":{bytes}}}",
                json_escape(name)
            ))?;
        let text = if cmd == "media-eject" {
            "disc ejected".to_string()
        } else {
            format!("inserted {name} ({} KiB)", bytes / 1024)
        };
        self.event(machine, "media", &text);
        Ok(())
    }

    fn media_json(&self, machine: &Machine, id: usize) -> String {
        let drive = machine.cdrom_state();
        let state = drive.as_ref();
        let inserted = state.is_some_and(|s| s.inserted);
        let name = match (&self.media_name, inserted) {
            (Some(name), true) => format!("\"{}\"", json_escape(name)),
            _ => "null".into(),
        };
        let upload = self.upload.as_ref().map_or("null".into(), |upload| {
            let (received, files) = upload.progress();
            format!(
                "{{\"kind\":\"{}\",\"name\":\"{}\",\"mine\":{},\"received\":{received},\"files\":{files}}}",
                if upload.is_iso() { "iso" } else { "files" },
                json_escape(&upload.name),
                upload.owner == id
            )
        });
        let remote = inserted && self.remote.is_some();
        let stats = self.remote.as_ref().map(RemoteCd::stats).or(self.remote_stats)
            .map_or("null".into(), |s| format!("{{\"requests\":{},\"chunks\":{},\"bytes\":{},\"stall_us\":{},\"max_stall_us\":{}}}",
                s.requests, s.chunks, s.bytes, s.stall_us, s.max_stall_us));
        format!(
            "{{\"type\":\"media\",\"ok\":true,\"step\":{},\"drive\":{},\"inserted\":{inserted},\"tray_open\":{},\"locked\":{},\"name\":{name},\"limit\":{},\"upload\":{upload},\"remote\":{remote},\"tools\":{},\"saves\":{},\"remote_stats\":{stats}}}",
            machine.step_count(),
            drive.is_some(),
            state.is_some_and(|s| s.tray_open),
            state.is_some_and(|s| s.locked),
            MEDIA_LIMIT,
            self.tools_iso.is_file(),
            self.save_dir.is_some()
        )
    }
}

// A finite debugger request is a job, not a blocking call: other clients can
// read logs, inspect the current machine, or pause it between every slice.
struct Job {
    client: usize,
    cmd: String,
    start: u64,
    deadline: u64,
    slice: u64,
    needle: String,
    matcher: ByteMatcher,
    serial_seen: u64,
    stable_needed: u64,
    stable_count: u64,
    last_hash: String,
    sampled_at: Option<u64>,
}
impl Job {
    fn is_command(cmd: &str) -> bool {
        matches!(
            cmd,
            "run-steps" | "run-until-step" | "wait-text" | "wait-serial" | "wait-frame-stable"
        )
    }
    fn new(
        client: usize,
        cmd: &str,
        message: &str,
        machine: &Machine,
        session: &WsSession,
    ) -> Result<Self, String> {
        let start = machine.step_count();
        let deadline = match cmd {
            "run-steps" => {
                start.saturating_add(json_u64(message, "steps")?.unwrap_or(session.slice_steps))
            }
            "run-until-step" => json_u64(message, "step")?
                .ok_or("run-until-step missing step")?
                .max(start),
            _ => start
                .saturating_add(json_u64(message, "timeout_steps")?.unwrap_or(session.slice_steps)),
        };
        let needle = if matches!(cmd, "wait-text" | "wait-serial") {
            json_string(message, "text")?.ok_or("wait requires text")?
        } else {
            String::new()
        };
        Ok(Self {
            client,
            cmd: cmd.into(),
            start,
            deadline,
            slice: json_u64(message, "slice_steps")?
                .unwrap_or(session.slice_steps)
                .max(1),
            matcher: ByteMatcher::new(needle.as_bytes()),
            needle,
            serial_seen: session.serial_cursor,
            stable_needed: json_u64(message, "count")?.unwrap_or(2).max(1),
            stable_count: 0,
            last_hash: String::new(),
            sampled_at: None,
        })
    }
    fn poll(
        &mut self,
        machine: &Machine,
        stop: &Option<GuestStepStatus>,
        session: &mut WsSession,
    ) -> Result<Option<String>, String> {
        // A realtime HLT waits for an actual device/input deadline. It is a
        // host scheduling yield, not completion/failure of a debugger job.
        let stop = if machine.uses_realtime_clock() && matches!(stop, Some(GuestStepStatus::Halted))
        {
            &None
        } else {
            stop
        };
        let matched = match self.cmd.as_str() {
            "wait-text" => machine.vga().text_contains(&self.needle),
            "wait-serial" => {
                let (bytes, end) = machine.serial_since(self.serial_seen);
                self.serial_seen = end;
                self.matcher.observe(bytes)
            }
            "wait-frame-stable" => {
                if self.sampled_at != Some(machine.step_count()) {
                    self.sampled_at = Some(machine.step_count());
                    let hash = capture_frame(machine)?.hash;
                    if hash == self.last_hash {
                        self.stable_count += 1;
                    } else {
                        self.last_hash = hash;
                        self.stable_count = 1;
                    }
                }
                self.stable_count >= self.stable_needed
            }
            _ => false,
        };
        let timeout = machine.step_count() >= self.deadline;
        if !matched && !timeout && stop.is_none() {
            return Ok(None);
        }
        if self.cmd.starts_with("run-") {
            return Ok(Some(format!(
                "{{\"type\":\"{}\",\"ok\":{},\"step\":{},\"start_step\":{},\"end_step\":{},\"ran\":{},\"stop\":{},\"serial_hex\":\"{}\"}}",
                self.cmd,
                stop.is_none() || matches!(stop, Some(GuestStepStatus::PoweredOff)),
                machine.step_count(),
                self.start,
                machine.step_count(),
                machine.step_count() - self.start,
                stop_json(stop),
                session.take_serial_hex(machine)
            )));
        }
        let error = if matched {
            ""
        } else if stop.is_some() {
            "guest-stopped"
        } else {
            "timeout"
        };
        let mode = machine.vga().mode_info();
        Ok(Some(format!(
            "{{\"type\":\"{}\",\"ok\":{},\"step\":{},\"start_step\":{},\"error\":\"{error}\",\"stop\":{},\"text\":\"{}\",\"serial_hex\":\"{}\",\"matched_hex\":\"{}\",\"hash\":\"{}\",\"last_hash\":\"{}\",\"matched\":\"{}\",\"timeout_steps\":{},\"last_mode\":\"{}\",\"count\":{},\"width\":{},\"height\":{},\"format\":{}}}",
            self.cmd,
            matched,
            machine.step_count(),
            self.start,
            stop_json(stop),
            json_escape(&machine.text_snapshot()),
            session.take_serial_hex(machine),
            hex_encode(self.needle.as_bytes()),
            self.last_hash,
            self.last_hash,
            json_escape(&self.needle),
            self.deadline - self.start,
            mode_name(mode.mode),
            self.stable_needed,
            mode.width,
            mode.height,
            ws::PIXEL_FORMAT_RGBA
        )))
    }
}

/// A console server: socket threads feed one request channel, and the host
/// loop that owns the machine handles requests between guest slices.
/// r86-run's `serve_ws` drives execution itself; the handheld calls `poll`
/// and `run_slice` from its own display loop.
pub struct Remote {
    rx: mpsc::Receiver<Request>,
    service: Service,
    slice_steps: u64,
    record: Option<Arc<fs::File>>,
    port: u16,
    /// Bound to loopback: only this computer can connect.
    local: bool,
    #[cfg(target_os = "horizon")]
    lan_host: Option<String>,
    access: Option<Arc<ws::AccessCode>>,
    stop: Arc<AtomicBool>,
}

impl Remote {
    /// Serves the console on `listener`: open to the local network like a
    /// home BMC, or to this computer only when bound to loopback (the Mac
    /// and Windows apps). `jobs` enables finite debugger jobs, which need a host loop
    /// that steps the machine for them. With `save_dir`, uploaded discs are
    /// saved there instead of held in memory. `tools_iso` is the r86 tools
    /// disc media-tools inserts; it may be missing. `access` gates upgrades
    /// on the iOS console; other callers pass None.
    pub fn new(
        listener: TcpListener,
        slice_steps: u64,
        record_path: Option<&str>,
        jobs: bool,
        save_dir: Option<PathBuf>,
        tools_iso: PathBuf,
        access: Option<ws::AccessCode>,
    ) -> Result<Self, String> {
        let record = record_path
            .map(|path| {
                fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(path)
                    .map(Arc::new)
                    .map_err(|e| format!("failed to open websocket record {path}: {e}"))
            })
            .transpose()?;
        let local = listener
            .local_addr()
            .is_ok_and(|addr| addr.ip().is_loopback());
        #[cfg(target_os = "horizon")]
        let lan_host = if local { None } else { lan_address() };
        let access = access.map(Arc::new);
        let (rx, port, stop) = listen(listener, access.clone())?;
        let mut service = Service::new();
        service.jobs = jobs;
        service.save_dir = save_dir;
        service.tools_iso = tools_iso;
        Ok(Self {
            rx,
            service,
            slice_steps,
            record,
            port,
            local,
            #[cfg(target_os = "horizon")]
            lan_host,
            access,
            stop,
        })
    }

    /// The address to open: 127.0.0.1 for a loopback console, else the one
    /// other devices on the network reach. Includes the access code when set.
    #[allow(dead_code)] // The embedding API; r86-run drives itself.
    pub fn url(&self) -> String {
        let host = if self.local {
            "127.0.0.1".into()
        } else {
            #[cfg(target_os = "horizon")]
            let host = self.lan_host.clone();
            #[cfg(not(target_os = "horizon"))]
            let host = lan_address();
            host.unwrap_or_else(|| "this-device".into())
        };
        let mut url = format!("http://{host}:{}/", self.port);
        if let Some(access) = &self.access {
            url.push_str("?code=");
            url.push_str(&access.code);
        }
        url
    }

    /// Whether the console wants the guest to run (Resume, Power on) or not
    /// (Pause, Power off, a stop).
    #[allow(dead_code)]
    pub fn running(&self) -> bool {
        self.service.running
    }

    /// Boots a powered-off VM, as the console's Power on does.
    #[allow(dead_code)]
    pub fn power_on(&mut self, machine: &mut Machine) -> Result<(), String> {
        self.service.power_on(machine)
    }

    /// Only a shutdown requested from the browser keeps an embedded VM
    /// available for offline disk access. The standalone server always stays.
    #[allow(dead_code)]
    pub fn requested_shutdown(&self, machine: &Machine) -> bool {
        self.service.shutdown_boot == Some(machine.reset_count())
    }

    /// A local shutdown supersedes an earlier web power-button request.
    #[allow(dead_code)]
    pub fn local_power_button(&mut self, machine: &mut Machine) {
        self.service.shutdown_boot = None;
        machine.press_power_button();
    }

    /// Reboots from the device's own menu, as the console's reset does, but
    /// keeps the VM running.
    #[allow(dead_code)]
    pub fn reset(&mut self, machine: &mut Machine) -> Result<(), String> {
        self.service.cancel_file_put(machine);
        self.service.cancel_text(machine, None, "reset");
        machine.reboot()?;

        self.service
            .event(machine, "reset", "reset from the device");
        Ok(())
    }

    /// Records a disc change made on the device.
    #[allow(dead_code)]
    pub fn media_changed(&mut self, machine: &Machine, name: Option<String>) {
        self.service
            .retire_remote("Remote CD replaced on the device");
        let text = name
            .as_deref()
            .map_or("disc ejected".into(), |n| format!("inserted {n}"));
        self.service.media_name = name;
        self.service.event(machine, "media", &text);
    }

    /// A disc a browser inserted or ejected since the last call: the saved
    /// image, or None for an ejected or in-memory disc.
    #[allow(dead_code)]
    pub fn take_disc_change(&mut self) -> Option<Option<PathBuf>> {
        self.service.disc_change.take()
    }

    /// Stops serving, first releasing keys and buttons browsers still hold.
    #[allow(dead_code)]
    pub fn close(mut self, machine: &mut Machine) {
        self.service.cancel_file_put(machine);
        #[cfg(debug_assertions)]
        if let Some(profile) = self.service.profile.take() {
            profile.cancel(machine);
        }
        if let Some(remote) = &self.service.remote {
            remote.disconnect("Remote console closed");
        }
        self.service.check_remote(machine);
        for id in self.service.clients.keys().copied().collect::<Vec<_>>() {
            let _ = self.service.release_input(machine, id);
        }
    }

    /// Connected browsers and other WebSocket clients.
    #[allow(dead_code)]
    pub fn clients(&self) -> usize {
        self.service.clients.len()
    }

    #[allow(dead_code)]
    pub fn set_running(&mut self, machine: &Machine, running: bool) {
        self.service.running = running;
        let text = if running { "running" } else { "paused" };
        self.service.event(machine, "execution", text);
    }

    /// Handles every queued request without blocking.
    pub fn poll(&mut self, machine: &mut Machine) {
        self.service.check_remote(machine);
        while let Ok(request) = self.rx.try_recv() {
            self.handle(machine, request);
        }
    }

    /// Runs one guest slice for a host loop that drives execution itself,
    /// delivering typed text and recording stops for the console.
    #[allow(dead_code)]
    pub fn run_slice(
        &mut self,
        machine: &mut Machine,
        budget: u64,
    ) -> Result<r86::machine::RunReport, String> {
        if let Err(error) = self.service.deliver_text(machine, self.record.as_deref()) {
            self.service.failure(machine, &error);
            return Err(error);
        }
        let reset_count = machine.reset_count();
        let result = machine.run_realtime_slice(budget);
        self.service.after_run(machine, &result, reset_count);
        result
    }

    fn handle(&mut self, machine: &mut Machine, request: Request) {
        let service = &mut self.service;
        service.check_remote(machine);
        match request {
            Request::Connect(id, reply, remote) => {
                let session = WsSession::new(self.slice_steps, self.record.clone());
                let mut hello = Reply::text(session.hello(machine));
                hello.text.pop();
                hello.text.push_str(&format!(
                    ",\"client_id\":{id},\"tools\":{},\"execution\":{}}}",
                    service.tools_iso.is_file(),
                    service.state(machine)
                ));
                service.clients.insert(
                    id,
                    Client {
                        session,
                        reply: Arc::new(reply),
                        remote,
                    },
                );
                service.reply(id, hello);
            }
            Request::Disconnect(id) => {
                if let Err(error) = service.release_input(machine, id) {
                    service.failure(machine, &error);
                }
                if service.job.as_ref().is_some_and(|job| job.client == id) {
                    service.cancel_job(machine, "client disconnected");
                }
                if service
                    .upload
                    .as_ref()
                    .is_some_and(|upload| upload.owner == id)
                {
                    service.upload = None;
                }
                // An unfinished copy leaves no partial file behind.
                if service.file_put.as_ref().is_some_and(|put| put.owner == id) {
                    service.cancel_file_put(machine);
                }
                service.clients.remove(&id);
            }
            Request::Data(id, data) => {
                if !service.clients.contains_key(&id) {
                    return;
                }
                let result = if service.file_put.as_ref().is_some_and(|put| put.owner == id) {
                    service.file_data(machine, &data)
                } else {
                    service.media_data(id, &data)
                };
                let text = result.unwrap_or_else(|error| {
                    service.event(machine, "command-error", &error);
                    error_json(machine.step_count(), &error)
                });
                service.reply(id, Reply::text(text));
            }
            Request::Command(id, message) => {
                if !service.clients.contains_key(&id) {
                    return;
                }
                match service.command(machine, id, &message) {
                    Ok(Some(reply)) => service.reply(id, reply),
                    Ok(None) => {}
                    Err(error) => {
                        service.event(machine, "command-error", &error);
                        service.reply(id, Reply::text(error_json(machine.step_count(), &error)))
                    }
                }
            }
        }
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        // Dropping the service closes every client's reply channel.
        self.service.retire_remote("Remote console closed");
        stop_listening(&self.stop, self.port);
    }
}

/// The console page without a machine: receives one disk or CD image from a
/// browser for the handheld's New VM wizard and saves it in `dir`, named as
/// in media.rs. Same page, port range and transport as `Remote`.
#[allow(dead_code)] // The handheld's; r86-run has no wizard.
pub struct Import {
    rx: mpsc::Receiver<Request>,
    port: u16,
    stop: Arc<AtomicBool>,
    kind: ImageKind,
    dir: PathBuf,
    clients: BTreeMap<usize, mpsc::SyncSender<Reply>>,
    /// The image arriving and its announced size.
    upload: Option<(Upload, u64)>,
    saved: Option<PathBuf>,
}

impl Import {
    pub fn new(listener: TcpListener, kind: ImageKind, dir: PathBuf) -> Result<Self, String> {
        let (rx, port, stop) = listen(listener, None)?;
        Ok(Self {
            rx,
            port,
            stop,
            kind,
            dir,
            clients: BTreeMap::new(),
            upload: None,
            saved: None,
        })
    }

    /// The page's address on the local network, if this device has one.
    pub fn url(&self) -> Option<String> {
        lan_address().map(|host| format!("http://{host}:{}/", self.port))
    }

    /// The image arriving: its name, bytes received and size.
    pub fn progress(&self) -> Option<(&str, u64, u64)> {
        let (upload, size) = self.upload.as_ref()?;
        Some((&upload.name, upload.progress().0, *size))
    }

    /// Handles queued requests; returns the saved image once a browser has
    /// sent all of it.
    pub fn poll(&mut self) -> Option<PathBuf> {
        while let Ok(request) = self.rx.try_recv() {
            self.handle(request);
        }
        self.saved.take()
    }

    fn handle(&mut self, request: Request) {
        let (id, text) = match request {
            Request::Connect(id, reply, _) => {
                self.clients.insert(id, reply);
                let hello = format!(
                    "{{\"type\":\"hello\",\"ok\":true,\"version\":1,\"client_id\":{id},\"import\":\"{}\"}}",
                    self.kind.name()
                );
                (id, Ok(hello))
            }
            Request::Disconnect(id) => {
                self.clients.remove(&id);
                if self
                    .upload
                    .as_ref()
                    .is_some_and(|(upload, _)| upload.owner == id)
                {
                    self.upload = None;
                }
                return;
            }
            Request::Command(id, message) => (id, self.command(id, &message)),
            Request::Data(id, data) => (id, self.data(id, &data)),
        };
        let text = text.unwrap_or_else(|error| error_json(0, &error));
        if let Some(client) = self.clients.get(&id) {
            let _ = client.try_send(Reply::text(text));
        }
    }

    fn command(&mut self, id: usize, message: &str) -> Result<String, String> {
        let mine = self
            .upload
            .as_ref()
            .is_some_and(|(upload, _)| upload.owner == id);
        match json_string(message, "cmd")?.as_deref() {
            Some("import-begin") => {
                if self.upload.is_some() && !mine {
                    return Err("Another browser is sending an image.".into());
                }
                let name = json_string(message, "name")?.unwrap_or_default();
                let size = json_u64(message, "size")?.ok_or("import-begin missing size")?;
                let upload = match self.kind {
                    ImageKind::Cd => Upload::iso(id, &name, size, Some(&self.dir))?,
                    ImageKind::Disk => Upload::disk(id, &name, size, &self.dir)?,
                };
                self.upload = Some((upload, size));
                Ok("{\"type\":\"import\",\"ok\":true}".to_string())
            }
            Some("import-end") if mine => {
                let (upload, _) = self.upload.take().unwrap();
                let Image::File(_, path) = upload.finish(Some(&self.dir))? else {
                    unreachable!("imports are saved")
                };
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let reply = format!(
                    "{{\"type\":\"import\",\"ok\":true,\"name\":\"{}\"}}",
                    json_escape(&name)
                );
                self.saved = Some(path);
                Ok(reply)
            }
            Some("import-end") => Err("No image is being sent.".into()),
            Some("import-cancel") => {
                if mine {
                    self.upload = None;
                }
                Ok("{\"type\":\"import\",\"ok\":true}".to_string())
            }
            _ => Err("This page only receives an image: no VM is running.".into()),
        }
    }

    fn data(&mut self, id: usize, data: &[u8]) -> Result<String, String> {
        let (upload, _) = self
            .upload
            .as_mut()
            .filter(|(upload, _)| upload.owner == id)
            .ok_or("No image is being sent.")?;
        upload.write(data)?;
        Ok(format!(
            "{{\"type\":\"import-data\",\"ok\":true,\"received\":{}}}",
            upload.progress().0
        ))
    }
}

impl Drop for Import {
    fn drop(&mut self) {
        stop_listening(&self.stop, self.port);
    }
}

fn socket_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<T>> {
    let builder = std::thread::Builder::new();
    #[cfg(target_os = "horizon")]
    let builder = builder.stack_size(256 << 10);
    builder.spawn(work)
}

/// Accepts page and WebSocket connections on `listener`; each socket gets its
/// own worker thread, which owns only the socket and bounded messages.
fn listen(
    listener: TcpListener,
    access: Option<Arc<ws::AccessCode>>,
) -> Result<(mpsc::Receiver<Request>, u16, Arc<AtomicBool>), String> {
    // The 3DS shares one SOC IPC session across the UI and socket threads.
    #[cfg(target_os = "horizon")]
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let (tx, rx) = mpsc::sync_channel(if cfg!(target_os = "horizon") { 4 } else { 64 });
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    socket_thread(move || {
        let active = Arc::new(AtomicUsize::new(0));
        for (id, stream) in listener.incoming().enumerate() {
            if stopping.load(Ordering::Relaxed) {
                break;
            }
            let stream = match stream {
                Ok(stream) => stream,
                #[cfg(target_os = "horizon")]
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            if active.load(Ordering::Relaxed) >= if cfg!(target_os = "horizon") { 4 } else { 32 } {
                continue;
            }
            active.fetch_add(1, Ordering::Relaxed);
            let count = active.clone();
            let tx = tx.clone();
            let access = access.clone();
            if socket_thread(move || {
                let _ = connection(stream, id, &tx, access.as_deref());
                let _ = tx.send(Request::Disconnect(id));
                count.fetch_sub(1, Ordering::Relaxed);
            })
            .is_err()
            {
                active.fetch_sub(1, Ordering::Relaxed);
            }
        }
    })
    .map_err(|e| format!("Cannot start remote listener: {e}"))?;
    Ok((rx, port, stop))
}

/// Wakes the accept loop so it sees the stop flag.
fn stop_listening(stop: &AtomicBool, port: u16) {
    stop.store(true, Ordering::Relaxed);
    if !cfg!(target_os = "horizon") {
        let _ = std::net::TcpStream::connect(("127.0.0.1", port));
    }
}

/// The address other devices reach this host at: the source address of the
/// default route (connecting a UDP socket sends nothing), else, on a Unix LAN
/// without one, an interface's IPv4 address, preferring interfaces that are up.
#[allow(dead_code)]
#[cfg(not(target_os = "horizon"))]
fn lan_address() -> Option<String> {
    let routed = || {
        let socket = std::net::UdpSocket::bind(("0.0.0.0", 0)).ok()?;
        socket.connect(("192.0.2.1", 9)).ok()?;
        let ip = socket.local_addr().ok()?.ip();
        (!ip.is_unspecified()).then(|| ip.to_string())
    };
    #[cfg(unix)]
    return routed().or_else(interface_address);
    #[cfg(not(unix))]
    routed()
}

#[cfg(target_os = "horizon")]
fn lan_address() -> Option<String> {
    unsafe extern "C" {
        fn gethostid() -> u32;
    }
    let ip = std::net::Ipv4Addr::from(unsafe { gethostid() }.to_ne_bytes());
    (!ip.is_unspecified() && !ip.is_broadcast()).then(|| ip.to_string())
}

#[cfg(all(unix, not(target_os = "horizon")))]
#[allow(dead_code)]
fn interface_address() -> Option<String> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    let mut best: Option<(bool, std::net::Ipv4Addr)> = None;
    // SAFETY: getifaddrs returns a list this function only reads and then
    // releases with freeifaddrs; AF_INET entries hold a sockaddr_in.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return None;
        }
        let mut entry = list;
        while let Some(ifa) = entry.as_ref() {
            entry = ifa.ifa_next;
            if ifa.ifa_addr.is_null() || i32::from((*ifa.ifa_addr).sa_family) != libc::AF_INET {
                continue;
            }
            let addr = &*ifa.ifa_addr.cast::<libc::sockaddr_in>();
            let ip = std::net::Ipv4Addr::from(u32::from_be(addr.sin_addr.s_addr));
            let up = ifa.ifa_flags & libc::IFF_UP as libc::c_uint != 0;
            if !ip.is_loopback() && best.is_none_or(|(best_up, _)| up && !best_up) {
                best = Some((up, ip));
            }
        }
        libc::freeifaddrs(list);
    }
    best.map(|(_, ip)| ip.to_string())
}

pub fn serve_ws(
    addr: &str,
    slice_steps: u64,
    record_path: Option<&str>,
    tools_iso: PathBuf,
    machine: &mut Machine,
    network: &mut Option<r86::network::UserNetwork>,
    audio: &mut r86::audio_output::AudioOutput,
) -> Result<(), String> {
    let listener = TcpListener::bind(addr).map_err(|e| format!("web server {addr}: {e}"))?;
    let local = listener.local_addr().map_err(|e| e.to_string())?;
    println!("web console: http://{local}/ (WebSocket: ws://{local}/ws)");
    let mut remote = Remote::new(
        listener,
        slice_steps,
        record_path,
        true,
        None,
        tools_iso,
        None,
    )?;
    remote
        .service
        .event(machine, "start", "server ready; paused");
    loop {
        if remote.service.running || remote.service.job.is_some() {
            remote.poll(machine);
        } else {
            let request = remote.rx.recv().map_err(|e| e.to_string())?;

            remote.handle(machine, request);
        }
        let service = &mut remote.service;
        let mut job = service.job.take();
        if let Some(ref mut job) = job {
            match job.poll(
                machine,
                &None,
                &mut service.clients.get_mut(&job.client).unwrap().session,
            ) {
                Ok(Some(text)) => {
                    service.reply(job.client, Reply::text(text));
                    continue;
                }
                Ok(None) => {}
                Err(error) => {
                    service.reply(
                        job.client,
                        Reply::text(error_json(machine.step_count(), &error)),
                    );
                    continue;
                }
            }
        }
        if !service.running && job.is_none() {
            continue;
        }
        if let Err(error) = service.deliver_text(machine, remote.record.as_deref()) {
            service.failure(machine, &error);
            if let Some(job) = job {
                service.reply(
                    job.client,
                    Reply::text(error_json(machine.step_count(), &error)),
                );
            }
            continue;
        }
        let budget = job
            .as_ref()
            .map_or(slice_steps, |job| {
                (job.deadline - machine.step_count()).min(job.slice)
            })
            .min(slice_steps);
        let reset_count = machine.reset_count();
        if let Some(net) = network {
            net.poll(machine).map_err(|e| format!("network: {e}"))?;
        }
        let result = machine.run_steps(budget);
        audio.pump(machine)?;
        service.after_run(machine, &result, reset_count);
        match result {
            Ok(report) => {
                if let Some(mut job) = job {
                    match job.poll(
                        machine,
                        &report.stop,
                        &mut service.clients.get_mut(&job.client).unwrap().session,
                    ) {
                        Ok(Some(text)) => service.reply(job.client, Reply::text(text)),
                        Ok(None) => service.job = Some(job),
                        Err(error) => service.reply(
                            job.client,
                            Reply::text(error_json(machine.step_count(), &error)),
                        ),
                    }
                }
                if matches!(report.stop, Some(GuestStepStatus::PoweredOff)) {
                    // The machine flushed its disks at S5. The server stays up,
                    // like a BMC: files, media and power-on remain available.
                    println!("guest powered off after {} steps", machine.step_count());
                }
                if matches!(report.stop, Some(GuestStepStatus::Halted)) {
                    if let Some(wait) = r86::network::halted_wait(machine, network.as_ref()) {
                        std::thread::sleep(wait);
                    }
                }
            }
            Err(error) => {
                if let Some(job) = job {
                    service.reply(
                        job.client,
                        Reply::text(error_json(machine.step_count(), &error)),
                    );
                }
            }
        }
    }
}

fn connection(
    stream: std::net::TcpStream,
    id: usize,
    tx: &mpsc::SyncSender<Request>,
    access: Option<&ws::AccessCode>,
) -> Result<(), String> {
    let Some(mut socket) = ws::WebSocket::accept(stream, access)? else {
        return Ok(());
    };
    // The insert acknowledgement and the first unsolicited read may queue
    // together before the writer runs. Control requests still cannot pipeline.
    let (reply_tx, reply_rx) = mpsc::sync_channel(2);
    let binding = Arc::new(Mutex::new(RemoteSlot::default()));
    tx.send(Request::Connect(id, reply_tx, binding.clone()))
        .map_err(|e| e.to_string())?;
    let mut reader = socket.reader()?;
    let requests = tx.clone();
    let in_flight = Arc::new(AtomicBool::new(false));
    let reading = in_flight.clone();
    // A separate reader notices disconnect even during a long debugger job.
    // Request pipelining is rejected; every command owns its JSON/binary reply.
    let reader_thread = socket_thread(move || {
        loop {
            let request = match reader.read_message() {
                Ok(ws::Message::Text(text)) => {
                    if json_string(&text, "cmd").ok().flatten().as_deref()
                        == Some("media-read-error")
                    {
                        let remote = binding.lock().unwrap().disc.clone();
                        let result = (|| {
                            let remote = remote.ok_or("No remote CD on this connection")?;
                            let id = json_u64(&text, "id")?.ok_or("media-read-error missing id")?;
                            let error = json_string(&text, "error")?
                                .ok_or("media-read-error missing error")?;
                            remote.read_error(id, &error)
                        })();
                        if result.is_err() {
                            break;
                        }
                        continue;
                    }
                    Request::Command(id, text)
                }
                Ok(ws::Message::Binary(data)) => {
                    if let Some(remote) = binding.lock().unwrap().disc.clone() {
                        if remote.reply(data).is_err() {
                            break;
                        }
                        continue;
                    }
                    Request::Data(id, data)
                }
                _ => break,
            };
            if reading.swap(true, Ordering::SeqCst) || requests.send(request).is_err() {
                break;
            }
        }
        // Wake a blocked read before touching the core's command queue.
        {
            let mut slot = binding.lock().unwrap();
            slot.closed = true;
            if let Some(remote) = &slot.disc {
                remote.disconnect("Remote CD connection closed");
            }
        }
        let _ = requests.send(Request::Disconnect(id));
    })
    .map_err(|e| format!("Cannot start remote reader: {e}"))?;
    let result = (|| {
        while let Ok(reply) = reply_rx.recv() {
            if !reply.unsolicited {
                in_flight.store(false, Ordering::SeqCst);
            }
            socket.send_text(&reply.text)?;
            if let Some(binary) = reply.binary {
                socket.send_binary(&binary)?;
            }
            if reply.close {
                break;
            }
        }
        Ok(())
    })();
    socket.shutdown();
    let _ = reader_thread.join();
    result
}

#[cfg(test)]
pub(super) mod import_tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpStream;
    use std::time::Duration;

    #[test]
    fn frame_generation_changes_only_for_a_new_image_after_the_poll_period() {
        let mut service = Service::new();
        let mut machine = Machine::new_firmware(2 << 20, r86::FirmwareDisplay::Vga).unwrap();
        machine
            .load_bootsector(include_bytes!("../../tests/bootsectors/ws_ps2_vga.bin"))
            .unwrap();
        machine.enter_bootsector();
        let start = Instant::now();
        let ms = Duration::from_millis;
        service.sample_frame(&machine, start);
        let first = service.frame.clone().unwrap();
        let id = service.frame_id;
        machine.run_steps(2000).unwrap();
        service.sample_frame(&machine, start + ms(49));
        assert_eq!(service.frame_id, id);
        service.sample_frame(&machine, start + ms(50));
        assert_eq!(service.frame_id, id + 1);
        let changed = service.frame.clone().unwrap();
        assert_ne!(
            first[ws::FRAME_HEADER_LEN..],
            changed[ws::FRAME_HEADER_LEN..]
        );
        service.sample_frame(&machine, start + ms(100));
        assert_eq!(service.frame_id, id + 1);
        assert!(Arc::ptr_eq(service.frame.as_ref().unwrap(), &changed));
        let poll = format!(r#"{{"cmd":"frame","since":{}}}"#, id + 1);
        let reply = service.command(&mut machine, 1, &poll).unwrap().unwrap();
        assert!(reply.binary.is_none());
    }

    #[cfg(debug_assertions)]
    #[test]
    fn session_profile_commands_errors_disconnect_and_close() {
        let mut service = Service::new();
        for id in [1, 2] {
            service.clients.insert(
                id,
                Client {
                    session: WsSession::new(1000, None),
                    reply: Arc::new(mpsc::sync_channel(2).0),
                    remote: Arc::new(Mutex::new(RemoteSlot::default())),
                },
            );
        }
        let mut machine = Machine::new(0x10000);
        #[cfg(a64_jit)]
        machine.set_jit_enabled(true).unwrap();
        let hello = service
            .command(&mut machine, 1, r#"{"cmd":"hello"}"#)
            .unwrap()
            .unwrap()
            .text;
        assert_eq!(json_bool(&hello, "profiling").unwrap(), Some(true));
        assert_eq!(
            json_bool(&service.state(&machine), "profile_active").unwrap(),
            Some(false)
        );
        assert!(
            service
                .command(&mut machine, 1, r#"{"cmd":"profile-stop"}"#)
                .is_err()
        );
        service.running = true;
        let start = service
            .command(&mut machine, 1, r#"{"cmd":"profile-start"}"#)
            .unwrap()
            .unwrap()
            .text;
        assert_eq!(json_bool(&start, "active").unwrap(), Some(true));
        assert!(service.running);
        assert!(
            service
                .command(&mut machine, 1, r#"{"cmd":"profile-start"}"#)
                .is_err()
        );
        let mut remote = Remote {
            rx: mpsc::channel().1,
            service,
            slice_steps: 1000,
            record: None,
            port: 0,
            local: true,
            access: None,
            stop: Arc::new(AtomicBool::new(false)),
        };
        remote.handle(&mut machine, Request::Disconnect(1));
        assert_eq!(
            json_bool(&remote.service.state(&machine), "profile_active").unwrap(),
            Some(true)
        );
        let stop = remote
            .service
            .command(&mut machine, 2, r#"{"cmd":"profile-stop"}"#)
            .unwrap()
            .unwrap()
            .text;
        assert_eq!(json_bool(&stop, "active").unwrap(), Some(false));
        let markdown = json_string(&stop, "markdown").unwrap().unwrap();
        assert!(markdown.starts_with("# Session profile\n"));
        assert!(markdown.contains("Scheduled steps: 0"));
        assert!(!stop.contains("\"path\""));
        assert!(remote.service.running);
        remote
            .service
            .command(&mut machine, 2, r#"{"cmd":"profile-start"}"#)
            .unwrap();
        remote.close(&mut machine);
        #[cfg(a64_jit)]
        assert!(machine.set_jit_profiling(false).is_none());
    }

    #[test]
    fn debug_memory_commands_validate_and_record_committed_writes() {
        let path =
            std::env::temp_dir().join(format!("r86-memory-record-{}.jsonl", std::process::id()));
        let record = Arc::new(fs::File::create(&path).unwrap());
        let mut service = Service::new();
        let (reply, _rx) = mpsc::sync_channel(2);
        service.clients.insert(
            1,
            Client {
                session: WsSession::new(1000, Some(record)),
                reply: Arc::new(reply),
                remote: Arc::new(Mutex::new(RemoteSlot::default())),
            },
        );
        let mut machine = Machine::new(0x10000);
        let mut boot = [0; 512];
        boot[..2].copy_from_slice(&[0xeb, 0xfe]);
        boot[510..].copy_from_slice(&[0x55, 0xaa]);
        machine.load_bootsector(&boot).unwrap();
        machine.enter_bootsector();
        machine.run_steps(7).unwrap();
        let hello = service
            .command(&mut machine, 1, r#"{"cmd":"hello"}"#)
            .unwrap()
            .unwrap()
            .text;
        assert!(hello.contains("\"memory-write\""));
        for linear in [false, true] {
            let write = format!(
                r#"{{"cmd":"memory-write","address":16384,"hex":"01 AB ff","linear":{linear}}}"#
            );
            let ack = service
                .command(&mut machine, 1, &write)
                .unwrap()
                .unwrap()
                .text;
            assert_eq!(json_u64(&ack, "applied_step").unwrap(), Some(7));
            assert_eq!(json_u64(&ack, "bytes").unwrap(), Some(3));
            let read =
                format!(r#"{{"cmd":"memory","address":16384,"length":3,"linear":{linear}}}"#);
            let response = service
                .command(&mut machine, 1, &read)
                .unwrap()
                .unwrap()
                .text;
            assert_eq!(
                json_string(&response, "hex").unwrap().as_deref(),
                Some("01abff")
            );
            assert_eq!(json_bool(&response, "linear").unwrap(), Some(linear));
        }
        let original = machine.ram().to_vec();
        for command in [
            r#"{"cmd":"memory-write","address":16384,"hex":"01gg"}"#.to_string(),
            r#"{"cmd":"memory-write","address":16384,"hex":"0"}"#.into(),
            r#"{"cmd":"memory-write","address":65535,"hex":"aabb"}"#.into(),
            r#"{"cmd":"memory-write","address":-1,"hex":"aa"}"#.into(),
            r#"{"cmd":"memory-write","address":1.5,"hex":"aa"}"#.into(),
            r#"{"cmd":"memory-write","address":1e2,"hex":"aa"}"#.into(),
            r#"{"cmd":"memory-write","address":1,"hex":"aa","linear":"true"}"#.into(),
            r#"{"cmd":"memory","address":0,"length":65537}"#.into(),
            r#"{"cmd":"memory","address":0,"length":1.5}"#.into(),
            format!(
                r#"{{"cmd":"memory-write","address":0,"hex":"{}"}}"#,
                "ab".repeat(65537)
            ),
        ] {
            assert!(
                service.command(&mut machine, 1, &command).is_err(),
                "{command}"
            );
            assert_eq!(machine.ram(), original);
        }
        let recorded = fs::read_to_string(&path).unwrap();
        assert_eq!(recorded.lines().count(), 2);
        for (line, linear) in recorded.lines().zip([false, true]) {
            assert_eq!(json_u64(line, "step").unwrap(), Some(7));
            assert_eq!(
                json_string(line, "cmd").unwrap().as_deref(),
                Some("memory-write")
            );
            assert_eq!(
                parse_memory_write(line).unwrap(),
                (16384, linear, vec![1, 0xab, 0xff])
            );
        }
        drop(service);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn hello_and_status_name_the_active_engine() {
        let machine = Machine::new(0x10000);
        let session = WsSession::new(1000, None);
        for message in [session.hello(&machine), status_json(&machine, true)] {
            assert_eq!(
                json_string(&message, "engine").unwrap().as_deref(),
                Some(machine.engine_label())
            );
        }
    }

    #[test]
    fn remote_cd_socket_reply_bypasses_core_queue_and_disconnect_ejects() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut remote =
            Remote::new(listener, 1000, None, true, None, PathBuf::new(), None).unwrap();
        let mut machine = Machine::new(0x10000);
        machine.attach_secondary_cdrom(Vec::new());
        let (close, close_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut source = Browser::connect(port);
            assert!(source.recv().contains("hello"));
            let mut control = Browser::connect(port);
            assert!(control.recv().contains("hello"));
            assert!(
                source
                    .call(1, br#"{"cmd":"media-remote","name":"test","size":2048}"#)
                    .contains("\"remote\":true")
            );
            let read = source.recv();
            assert_eq!(json_u64(&read, "length").unwrap(), Some(2048));
            source.send(2, &[0xa5; 2048]);
            close_rx.recv().unwrap();
            drop(source);
            assert!(
                control
                    .call(1, br#"{"cmd":"media"}"#)
                    .contains("\"ok\":true")
            );
        });
        let start = std::time::Instant::now();
        while remote.service.remote.is_none() {
            remote.poll(&mut machine);
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(1));
        }
        let disc = remote.service.remote.as_ref().unwrap().clone();
        let mut data = Vec::new();
        // No poll while blocked: the socket worker must deliver this response.
        disc.read_into(0, 2048, &mut data).unwrap();
        assert_eq!(data, vec![0xa5; 2048]);
        close.send(()).unwrap();
        while !worker.is_finished() || machine.cdrom_state().unwrap().inserted {
            remote.poll(&mut machine);
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(1));
        }
        worker.join().unwrap();
        assert!(machine.cdrom_state().unwrap().tray_open);
    }

    #[test]
    fn remote_cd_and_tools_insert_preserve_media_on_error() {
        let path = std::env::temp_dir().join(format!("r86-media-tools-{}.iso", std::process::id()));
        let mut service = Service::new();
        service.tools_iso = path.clone();
        let (reply, _rx) = mpsc::sync_channel(2);
        service.clients.insert(
            1,
            Client {
                session: WsSession::new(1000, None),
                reply: Arc::new(reply),
                remote: Arc::new(Mutex::new(RemoteSlot::default())),
            },
        );
        let mut machine = Machine::new(0x10000);
        machine.attach_secondary_cdrom(Vec::new());
        for saves in [false, true] {
            service.save_dir = saves.then(std::env::temp_dir);
            assert!(
                service
                    .media_json(&machine, 1)
                    .contains(&format!("\"saves\":{saves}"))
            );
        }
        service.save_dir = None;
        assert!(
            service
                .command(&mut machine, 1, r#"{"cmd":"hello"}"#)
                .unwrap()
                .unwrap()
                .text
                .contains("\"tools\":false")
        );
        // A remote image larger than the upload cap needs no whole-image allocation.
        let insert = format!(
            "{{\"cmd\":\"media-remote\",\"size\":{}}}",
            MEDIA_LIMIT + 2048
        );
        assert!(
            service
                .command(&mut machine, 1, &insert)
                .unwrap()
                .unwrap()
                .text
                .contains("\"remote\":true")
        );
        assert!(
            service
                .command(&mut machine, 1, r#"{"cmd":"media-tools"}"#)
                .is_err()
        );
        assert!(machine.cdrom_state().unwrap().inserted);
        let disc = service.remote.as_ref().unwrap().clone();
        fs::write(&path, [0x5a; 2048]).unwrap();
        let result = service
            .command(&mut machine, 1, r#"{"cmd":"media-tools"}"#)
            .unwrap()
            .unwrap()
            .text;
        assert!(
            result.contains("\"tools\":true")
                && result.contains("\"remote\":false")
                && result.contains("r86 tools")
        );
        assert!(disc.error().is_some());
        machine.disconnect_cdrom(&disc);
        assert!(machine.cdrom_state().unwrap().inserted);
        assert!(service.command(&mut machine, 1, &insert).is_err()); // Fresh connection required.
        fs::remove_file(path).unwrap();
    }

    /// A minimal WebSocket client for the console and import tests.
    pub(crate) struct Browser(TcpStream);

    impl Browser {
        pub(crate) fn connect(port: u16) -> Self {
            let mut socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            socket
                .write_all(
                    b"GET /ws HTTP/1.1\r\nHost: r86\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                      Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
                )
                .unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                socket.read_exact(&mut byte).unwrap();
                head.push(byte[0]);
            }
            assert!(head.starts_with(b"HTTP/1.1 101"));
            Self(socket)
        }

        fn send(&mut self, opcode: u8, payload: &[u8]) {
            let mut frame = vec![0x80 | opcode];
            match payload.len() {
                len @ 0..126 => frame.push(0x80 | len as u8),
                len => {
                    frame.push(0x80 | 126);
                    frame.extend((len as u16).to_be_bytes());
                }
            }
            // A zero mask leaves the payload unchanged.
            frame.extend([0; 4]);
            frame.extend(payload);
            self.0.write_all(&frame).unwrap();
        }

        pub(crate) fn call(&mut self, opcode: u8, payload: &[u8]) -> String {
            self.send(opcode, payload);
            self.recv()
        }

        pub(crate) fn recv(&mut self) -> String {
            let mut head = [0; 2];
            self.0.read_exact(&mut head).unwrap();
            let len = match head[1] & 0x7f {
                126 => {
                    let mut len = [0; 2];
                    self.0.read_exact(&mut len).unwrap();
                    usize::from(u16::from_be_bytes(len))
                }
                len => usize::from(len),
            };
            let mut payload = vec![0; len];
            self.0.read_exact(&mut payload).unwrap();
            String::from_utf8(payload).unwrap()
        }
    }

    /// Runs `browse` against `import`, polling it as the wizard does.
    fn serve(import: &mut Import, browse: impl FnOnce(u16) + Send + 'static) -> Option<PathBuf> {
        let browser = std::thread::spawn({
            let port = import.port;
            move || browse(port)
        });
        let mut saved = None;
        while !browser.is_finished() {
            saved = saved.or(import.poll());
            std::thread::sleep(Duration::from_millis(1));
        }
        browser.join().unwrap();
        // Let the disconnect arrive.
        std::thread::sleep(Duration::from_millis(20));
        saved.or(import.poll())
    }

    #[test]
    fn import_saves_one_image_and_drops_an_abandoned_one() {
        let dir = std::env::temp_dir().join(format!("r86-import-{}", std::process::id()));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut import = Import::new(listener, ImageKind::Disk, dir.clone()).unwrap();
        let saved = serve(&mut import, |port| {
            let mut browser = Browser::connect(port);
            assert!(browser.recv().contains("\"import\":\"disk\""));
            let begin = r#"{"cmd":"import-begin","name":"My Disk.IMG","size":1024}"#;
            assert!(browser.call(1, begin.as_bytes()).contains("\"ok\":true"));
            assert!(browser.call(2, &[0x55; 512]).contains("\"received\":512"));
            assert!(browser.call(2, &[0x55; 512]).contains("\"received\":1024"));
            let end = browser.call(1, br#"{"cmd":"import-end"}"#);
            assert!(end.contains("\"name\":\"My Disk-"), "{end}");
        });
        let saved = saved.expect("the wizard gets the image");
        assert_eq!(fs::read(&saved).unwrap(), [0x55; 1024]);
        let name = saved.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("My Disk-") && name.ends_with(".img"),
            "{name}"
        );

        // A browser that leaves mid-image leaves nothing behind.
        let abandoned = serve(&mut import, |port| {
            let mut browser = Browser::connect(port);
            browser.recv();
            let begin = r#"{"cmd":"import-begin","name":"half.vhd","size":1024}"#;
            assert!(browser.call(1, begin.as_bytes()).contains("\"ok\":true"));
            browser.call(2, &[1; 512]);
        });
        assert!(abandoned.is_none());
        let files: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        assert_eq!(files, [saved]);
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod usb_tests {
    use super::*;
    #[test]
    fn usb_tablet_clients_record_union_and_disconnect_release() {
        let path = std::env::temp_dir().join(format!("r86-usb-ws-{}.jsonl", std::process::id()));
        let file = Arc::new(fs::File::create(&path).unwrap());
        let mut service = Service::new();
        for id in [1, 2] {
            service.clients.insert(
                id,
                Client {
                    session: WsSession::new(1000, Some(file.clone())),
                    reply: Arc::new(mpsc::sync_channel(1).0),
                    remote: Arc::new(Mutex::new(RemoteSlot::default())),
                },
            );
        }
        let mut machine = Machine::new(0x10000);
        assert!(
            service
                .command(
                    &mut machine,
                    1,
                    r#"{"cmd":"usb-tablet","x":100,"y":200,"buttons":1}"#
                )
                .is_err()
        );
        assert_eq!(service.clients[&1].session.tablet_buttons, 0);
        machine.attach_usb_tablet();
        service
            .command(
                &mut machine,
                1,
                r#"{"cmd":"usb-tablet","x":100,"y":200,"buttons":1}"#,
            )
            .unwrap();
        service
            .command(
                &mut machine,
                2,
                r#"{"cmd":"usb-tablet","x":300,"y":400,"buttons":2}"#,
            )
            .unwrap();
        service.release_input(&mut machine, 1).unwrap();
        service.release_input(&mut machine, 2).unwrap();
        let record = fs::read_to_string(&path).unwrap();
        let reports: Vec<_> = record
            .lines()
            .map(|line| parse_usb_tablet(line).unwrap())
            .collect();
        assert_eq!(
            reports,
            [
                (100, 200, 1, 0),
                (300, 400, 3, 0),
                (300, 400, 2, 0),
                (300, 400, 0, 0)
            ]
        );
        fs::remove_file(path).unwrap();
    }
}
