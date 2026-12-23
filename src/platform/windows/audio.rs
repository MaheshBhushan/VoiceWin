//! Microphone capture through `waveIn`, which resamples to 16 kHz mono itself.

use std::io;
use std::ptr::{addr_of, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

use bytes::Bytes;
use tokio::sync::{mpsc, oneshot};
use windows_sys::Win32::Media::Audio::*;

use crate::audio::SAMPLE_RATE;

const BUFFERS: usize = 8;
const BUFFER_SIZE: usize = 1280; // 40 ms
const HEADER_SIZE: u32 = size_of::<WAVEHDR>() as u32;

pub struct Capture {
    chunks: mpsc::UnboundedReceiver<Bytes>,
    stop: Arc<AtomicBool>,
}

impl Capture {
    /// `device` is an index into `input_devices()`; -1 is the system default.
    pub async fn start(device: i32) -> io::Result<Self> {
        let (sender, chunks) = mpsc::unbounded_channel();
        let (opened, result) = oneshot::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::Builder::new().name("microphone".into()).spawn(move || match open(device) {
            Ok(input) => {
                _ = opened.send(Ok(()));
                record(input, &sender, &stopped);
            }
            Err(e) => _ = opened.send(Err(e)),
        })?;
        result.await.map_err(io::Error::other)??;
        Ok(Self { chunks, stop })
    }

    /// The next piece of audio; `None` once recording ended. Cancel-safe.
    pub async fn read(&mut self) -> Option<Bytes> {
        self.chunks.recv().await
    }

    /// Stops recording. Audio captured before can still be read.
    pub fn stop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop();
    }
}

fn open(device: i32) -> io::Result<HWAVEIN> {
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 1,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    let id = match u32::try_from(device) {
        Ok(id) if id < unsafe { waveInGetNumDevs() } => id,
        _ => WAVE_MAPPER,
    };
    let mut input: HWAVEIN = null_mut();
    match unsafe { waveInOpen(&mut input, id, &format, 0, 0, CALLBACK_NULL) } {
        0 => Ok(input),
        error => Err(io::Error::other(format!("waveInOpen failed with code {error}"))),
    }
}

/// Records until asked to stop, then hands over what is left and closes `input`.
fn record(input: HWAVEIN, chunks: &mpsc::UnboundedSender<Bytes>, stop: &AtomicBool) {
    // The driver writes to both arrays, so neither may move until the end.
    let mut data = vec![[0u8; BUFFER_SIZE]; BUFFERS];
    let mut headers: Vec<WAVEHDR> = data
        .iter_mut()
        .map(|data| WAVEHDR { lpData: data.as_mut_ptr(), dwBufferLength: BUFFER_SIZE as u32, ..Default::default() })
        .collect();
    unsafe {
        for header in &mut headers {
            waveInPrepareHeader(input, header, HEADER_SIZE);
            waveInAddBuffer(input, header, HEADER_SIZE);
        }
        waveInStart(input);
        let mut next = 0;
        loop {
            let stopping = stop.load(Relaxed);
            if stopping {
                waveInReset(input); // Marks every buffer as done.
            }
            for _ in 0..BUFFERS {
                let header = &mut headers[next];
                if addr_of!(header.dwFlags).read_volatile() & WHDR_DONE == 0 {
                    break;
                }
                let length = addr_of!(header.dwBytesRecorded).read_volatile() as usize;
                if length > 0 {
                    _ = chunks.send(Bytes::copy_from_slice(std::slice::from_raw_parts(header.lpData, length)));
                }
                if !stopping {
                    waveInAddBuffer(input, header, HEADER_SIZE);
                }
                next = (next + 1) % BUFFERS;
            }
            if stopping {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        for header in &mut headers {
            waveInUnprepareHeader(input, header, HEADER_SIZE);
        }
        waveInClose(input);
    }
}

pub fn input_devices() -> Vec<String> {
    (0..unsafe { waveInGetNumDevs() })
        .map(|id| {
            let mut caps: WAVEINCAPSW = unsafe { std::mem::zeroed() };
            unsafe { waveInGetDevCapsW(id as usize, &mut caps, size_of::<WAVEINCAPSW>() as u32) };
            let name = caps.szPname;
            let length = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            String::from_utf16_lossy(&name[..length])
        })
        .collect()
}
