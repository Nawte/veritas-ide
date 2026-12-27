//! Interactive terminal line editing and keyboard shortcuts.
//! Piped input continues to use the ordinary line-based REPL.
use std::io::{self, Write};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    Up,
    Down,
    Control(char),
    F1,
    Eof,
    Ignore,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Line(String),
    /// A shortcut command; the current draft is preserved by the caller if needed.
    Shortcut(String),
    Eof,
}

#[derive(Default)]
pub struct Editor {
    pub history: Vec<String>,
}

pub fn shortcut(key: &Key) -> Option<&'static str> {
    match key {
        Key::Control('s') => Some("/save"),
        Key::Control('e') => Some("/export"),
        Key::Control('g') | Key::F1 => Some("/help"),
        Key::Control('t') => Some("/status"),
        _ => None,
    }
}

#[cfg(windows)]
mod platform {
    use super::Key;
    use std::io;

    type Handle = *mut core::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(n: u32) -> Handle;
        fn GetConsoleMode(h: Handle, mode: *mut u32) -> i32;
        fn SetConsoleMode(h: Handle, mode: u32) -> i32;
        fn ReadConsoleInputW(h: Handle, record: *mut InputRecord, len: u32, read: *mut u32) -> i32;
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct KeyEvent {
        down: i32,
        repeat: u16,
        virtual_key: u16,
        scan: u16,
        unicode: u16,
        control: u32,
    }

    #[repr(C)]
    union Event {
        key: KeyEvent,
        padding: [u32; 4],
    }

    #[repr(C)]
    struct InputRecord {
        event_type: u16,
        event: Event,
    }

    pub struct Terminal {
        input: Handle,
        output: Handle,
        input_mode: u32,
        output_mode: Option<u32>,
        pending: std::collections::VecDeque<Key>,
        high_surrogate: Option<u16>,
    }

    impl Terminal {
        pub fn open() -> io::Result<Self> {
            unsafe {
                let input = GetStdHandle(-10i32 as u32);
                let output = GetStdHandle(-11i32 as u32);
                let mut input_mode = 0;
                if GetConsoleMode(input, &mut input_mode) == 0 {
                    return Err(io::Error::last_os_error());
                }
                // Disable line input, echo, and processed input so shortcuts reach the editor.
                let mode = input_mode & !(0x0001 | 0x0002 | 0x0004 | 0x0200);
                if SetConsoleMode(input, mode) == 0 {
                    return Err(io::Error::last_os_error());
                }
                let mut out_mode = 0;
                let output_mode = if GetConsoleMode(output, &mut out_mode) != 0 {
                    if SetConsoleMode(output, out_mode | 0x0004) != 0 {
                        Some(out_mode)
                    } else {
                        None
                    }
                } else {
                    None
                };
                Ok(Self {
                    input,
                    output,
                    input_mode,
                    output_mode,
                    pending: Default::default(),
                    high_surrogate: None,
                })
            }
        }

        pub fn read_key(&mut self) -> io::Result<Key> {
            if let Some(k) = self.pending.pop_front() {
                return Ok(k);
            }
            loop {
                let mut record: InputRecord = unsafe { std::mem::zeroed() };
                let mut read = 0;
                if unsafe { ReadConsoleInputW(self.input, &mut record, 1, &mut read) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                if read == 0 || record.event_type != 1 {
                    continue;
                }
                let e = unsafe { record.event.key };
                if e.down == 0 {
                    continue;
                }
                let key = match e.virtual_key {
                    0x25 => Key::Left,
                    0x27 => Key::Right,
                    0x26 => Key::Up,
                    0x28 => Key::Down,
                    0x24 => Key::Home,
                    0x23 => Key::End,
                    0x2E => Key::Delete,
                    0x70 => Key::F1,
                    _ => match e.unicode {
                        0 => Key::Ignore,
                        13 | 10 => Key::Enter,
                        8 => Key::Backspace,
                        9 => Key::Char(' '),
                        1..=26 => Key::Control((b'a' + e.unicode as u8 - 1) as char),
                        0xD800..=0xDBFF => {
                            self.high_surrogate = Some(e.unicode);
                            Key::Ignore
                        }
                        0xDC00..=0xDFFF => match self.high_surrogate.take() {
                            Some(high) => {
                                let c = 0x10000 + (((high as u32) - 0xD800) << 10) + (e.unicode as u32 - 0xDC00);
                                char::from_u32(c).map(Key::Char).unwrap_or(Key::Ignore)
                            }
                            None => Key::Ignore,
                        },
                        c => char::from_u32(c as u32).map(Key::Char).unwrap_or(Key::Ignore),
                    },
                };
                for _ in 1..e.repeat.max(1) {
                    self.pending.push_back(key.clone());
                }
                return Ok(key);
            }
        }
    }

    impl Drop for Terminal {
        fn drop(&mut self) {
            unsafe {
                SetConsoleMode(self.input, self.input_mode);
                if let Some(mode) = self.output_mode {
                    SetConsoleMode(self.output, mode);
                }
            }
        }
    }
}

#[cfg(unix)]
mod platform {
    use super::Key;
    use std::io::{self, Read};
    use std::process::{Command, Stdio};

    pub struct Terminal {
        saved: String,
    }

    fn stty(args: &[&str]) -> io::Result<String> {
        let output = Command::new("stty")
            .args(args)
            .stdin(Stdio::inherit())
            .stderr(Stdio::null())
            .output()?;
        if !output.status.success() {
            return Err(io::Error::new(io::ErrorKind::Other, "stty failed"));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    impl Terminal {
        pub fn open() -> io::Result<Self> {
            let saved = stty(&["-g"])?;
            stty(&["-icanon", "-echo", "-isig", "min", "1", "time", "0"])?;
            Ok(Self { saved })
        }

        fn byte(&mut self) -> io::Result<Option<u8>> {
            let mut b = [0u8; 1];
            loop {
                match io::stdin().read(&mut b) {
                    Ok(0) => return Ok(None),
                    Ok(_) => return Ok(Some(b[0])),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
        }

        pub fn read_key(&mut self) -> io::Result<Key> {
            let Some(b) = self.byte()? else { return Ok(Key::Eof) };
            Ok(match b {
                b'\r' | b'\n' => Key::Enter,
                127 | 8 => Key::Backspace,
                b'\t' => Key::Char(' '),
                27 => {
                    match self.byte()? {
                        Some(b'[') => match self.byte()? {
                            Some(b'A') => Key::Up,
                            Some(b'B') => Key::Down,
                            Some(b'C') => Key::Right,
                            Some(b'D') => Key::Left,
                            Some(b'H') => Key::Home,
                            Some(b'F') => Key::End,
                            Some(n @ b'0'..=b'9') => {
                                let mut seq = vec![n];
                                while let Some(c) = self.byte()? {
                                    if c == b'~' || c.is_ascii_alphabetic() {
                                        break;
                                    }
                                    seq.push(c);
                                    if seq.len() > 8 { break; }
                                }
                                match seq.as_slice() {
                                    b"3" => Key::Delete,
                                    b"1" | b"7" => Key::Home,
                                    b"4" | b"8" => Key::End,
                                    b"11" => Key::F1,
                                    _ => Key::Ignore,
                                }
                            }
                            _ => Key::Ignore,
                        },
                        Some(b'O') => match self.byte()? {
                            Some(b'P') => Key::F1,
                            Some(b'H') => Key::Home,
                            Some(b'F') => Key::End,
                            _ => Key::Ignore,
                        },
                        _ => Key::Ignore,
                    }
                }
                1..=26 => Key::Control((b'a' + b - 1) as char),
                0..=31 => Key::Ignore,
                _ => {
                    let len = if b < 0x80 { 1 } else if b >> 5 == 0b110 { 2 } else if b >> 4 == 0b1110 { 3 } else if b >> 3 == 0b11110 { 4 } else { 1 };
                    let mut bytes = vec![b];
                    for _ in 1..len {
                        match self.byte()? {
                            Some(c) => bytes.push(c),
                            None => return Ok(Key::Eof),
                        }
                    }
                    String::from_utf8(bytes).ok()
                        .and_then(|s| s.chars().next())
                        .map(Key::Char)
                        .unwrap_or(Key::Ignore)
                }
            })
        }
    }

    impl Drop for Terminal {
        fn drop(&mut self) {
            let _ = stty(&[self.saved.as_str()]);
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use super::Key;
    use std::io;
    pub struct Terminal;
    impl Terminal {
        pub fn open() -> io::Result<Self> {
            Err(io::Error::new(io::ErrorKind::Unsupported, "unsupported terminal"))
        }
        pub fn read_key(&mut self) -> io::Result<Key> {
            Ok(Key::Eof)
        }
    }
}

pub use platform::Terminal;

fn redraw(out: &mut dyn Write, prompt: &str, buffer: &[char], cursor: usize) -> io::Result<()> {
    let text: String = buffer.iter().collect();
    write!(out, "\r\x1b[2K{}{}", prompt, text)?;
    let tail = buffer.len() - cursor;
    if tail > 0 {
        write!(out, "\x1b[{}D", tail)?;
    }
    out.flush()
}

impl Editor {
    pub fn read(&mut self, terminal: &mut Terminal, prompt: &str, multiline: bool) -> io::Result<Input> {
        let mut buffer: Vec<char> = Vec::new();
        let mut cursor = 0usize;
        let mut history_index = self.history.len();
        let mut draft: Vec<char> = Vec::new();
        let mut out = io::stdout();
        loop {
            let key = terminal.read_key()?;
            if !multiline {
                if let Some(command) = shortcut(&key) {
                    writeln!(out)?;
                    out.flush()?;
                    return Ok(Input::Shortcut(command.to_string()));
                }
            }
            match key {
                Key::Enter => {
                    writeln!(out)?;
                    out.flush()?;
                    let line: String = buffer.into_iter().collect();
                    if !multiline && !line.trim().is_empty() {
                        self.history.push(line.clone());
                        if self.history.len() > 200 {
                            self.history.remove(0);
                        }
                    }
                    return Ok(Input::Line(line));
                }
                Key::Eof => return Ok(Input::Eof),
                Key::Control('d') if buffer.is_empty() => {
                    writeln!(out)?;
                    return Ok(Input::Eof);
                }
                Key::Control('c') => {
                    writeln!(out, "^C")?;
                    return Ok(Input::Line(if multiline { "/cancel".into() } else { "/quit".into() }));
                }
                Key::Char(c) => {
                    buffer.insert(cursor, c);
                    cursor += 1;
                }
                Key::Backspace => {
                    if cursor > 0 {
                        cursor -= 1;
                        buffer.remove(cursor);
                    }
                }
                Key::Delete => {
                    if cursor < buffer.len() {
                        buffer.remove(cursor);
                    }
                }
                Key::Left => cursor = cursor.saturating_sub(1),
                Key::Right => cursor = (cursor + 1).min(buffer.len()),
                Key::Home | Key::Control('a') => cursor = 0,
                Key::End => cursor = buffer.len(),
                Key::Control('u') => {
                    buffer.clear();
                    cursor = 0;
                }
                Key::Control('l') => {
                    write!(out, "\x1b[2J\x1b[H")?;
                }
                Key::Up if !multiline => {
                    if history_index > 0 {
                        if history_index == self.history.len() {
                            draft = buffer.clone();
                        }
                        history_index -= 1;
                        buffer = self.history[history_index].chars().collect();
                        cursor = buffer.len();
                    }
                }
                Key::Down if !multiline => {
                    if history_index < self.history.len() {
                        history_index += 1;
                        buffer = if history_index == self.history.len() {
                            draft.clone()
                        } else {
                            self.history[history_index].chars().collect()
                        };
                        cursor = buffer.len();
                    }
                }
                _ => continue,
            }
            redraw(&mut out, prompt, &buffer, cursor)?;
        }
    }
}
