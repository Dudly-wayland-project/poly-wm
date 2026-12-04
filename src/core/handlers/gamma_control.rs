//! `zwlr_gamma_control_manager_v1`.
//!
//! Gamma tables are a property of a DRM CRTC rather than of the compositor
//! scene. The protocol bookkeeping lives here, while the backend owns the
//! actual DRM ioctl. One control is allowed per output; destroying it restores
//! the table that was present when the control was created.

use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, Ordering};

use smithay::output::{Output, WeakOutput};
use smithay::reexports::wayland_protocols_wlr::gamma_control::v1::server::zwlr_gamma_control_manager_v1::{
    Request as ManagerRequest, ZwlrGammaControlManagerV1,
};
use smithay::reexports::wayland_protocols_wlr::gamma_control::v1::server::zwlr_gamma_control_v1::{
    Error, Request as ControlRequest, ZwlrGammaControlV1,
};
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource};
use smithay::wayland::{Dispatch2, GlobalDispatch2};
use tracing::{debug, warn};

use crate::backend::GammaLut;
use crate::state::State;

/// User data of the gamma manager object.
pub struct GammaControlManagerData;

/// User data of the gamma manager global.
pub struct GammaControlGlobal;

/// State held by the compositor while one control owns an output.
pub struct GammaControlState {
    /// The protocol object, retained so output removal can notify its client.
    pub control: ZwlrGammaControlV1,
}

/// State attached to one protocol control object.
struct GammaControlData {
    output: Option<WeakOutput>,
    gamma_size: usize,
    valid: AtomicBool,
}

/// Announce `zwlr_gamma_control_manager_v1`.
pub(crate) fn create_global(display_handle: &DisplayHandle) {
    display_handle.create_global::<State, ZwlrGammaControlManagerV1, GammaControlGlobal>(
        1,
        GammaControlGlobal,
    );
}

impl GlobalDispatch2<ZwlrGammaControlManagerV1, State> for GammaControlGlobal {
    fn bind(
        &self,
        _state: &mut State,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrGammaControlManagerV1>,
        data_init: &mut DataInit<'_, State>,
    ) {
        data_init.init(resource, GammaControlManagerData);
    }
}

impl Dispatch2<ZwlrGammaControlManagerV1, State> for GammaControlManagerData {
    fn request(
        &self,
        state: &mut State,
        _client: &Client,
        _resource: &ZwlrGammaControlManagerV1,
        request: ManagerRequest,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, State>,
    ) {
        match request {
            ManagerRequest::GetGammaControl { id, output } => {
                create_control(state, data_init, id, &output);
            }
            ManagerRequest::Destroy => {}
            _ => {}
        }
    }
}

fn create_control(
    state: &mut State,
    data_init: &mut DataInit<'_, State>,
    id: New<ZwlrGammaControlV1>,
    wl_output: &WlOutput,
) {
    let output = Output::from_resource(wl_output);
    let Some(output) = output.filter(|candidate| {
        return state
            .core
            .space
            .outputs()
            .any(|live| return live == candidate);
    }) else {
        let control = data_init.init(
            id,
            GammaControlData {
                output: None,
                gamma_size: 0,
                valid: AtomicBool::new(false),
            },
        );
        control.failed();
        return;
    };

    if state.core.gamma_controls.contains_key(&output) {
        let control = data_init.init(
            id,
            GammaControlData {
                output: Some(output.downgrade()),
                gamma_size: 0,
                valid: AtomicBool::new(false),
            },
        );
        control.failed();
        return;
    }

    let gamma_size = match state.backend.acquire_output_gamma(&output) {
        Ok(size) if size > 0 => size,
        Ok(_) => {
            debug!(output = output.name(), "output has no gamma entries");
            let control = data_init.init(
                id,
                GammaControlData {
                    output: Some(output.downgrade()),
                    gamma_size: 0,
                    valid: AtomicBool::new(false),
                },
            );
            control.failed();
            return;
        }
        Err(err) => {
            debug!(output = output.name(), "gamma control unavailable: {err}");
            let control = data_init.init(
                id,
                GammaControlData {
                    output: Some(output.downgrade()),
                    gamma_size: 0,
                    valid: AtomicBool::new(false),
                },
            );
            control.failed();
            return;
        }
    };

    let control = data_init.init(
        id,
        GammaControlData {
            output: Some(output.downgrade()),
            gamma_size,
            valid: AtomicBool::new(true),
        },
    );
    control.gamma_size(gamma_size as u32);
    state
        .core
        .gamma_controls
        .insert(output, GammaControlState { control });
}

impl Dispatch2<ZwlrGammaControlV1, State> for GammaControlData {
    fn request(
        &self,
        state: &mut State,
        _client: &Client,
        resource: &ZwlrGammaControlV1,
        request: ControlRequest,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, State>,
    ) {
        match request {
            ControlRequest::SetGamma { fd } => {
                self.set_gamma(state, resource, fd);
            }
            ControlRequest::Destroy => {
                self.restore(state);
            }
            _ => {}
        }
    }

    fn destroyed(
        &self,
        state: &mut State,
        _client: smithay::reexports::wayland_server::backend::ClientId,
        _resource: &ZwlrGammaControlV1,
    ) {
        self.restore(state);
    }
}

impl GammaControlData {
    fn set_gamma(&self, state: &mut State, resource: &ZwlrGammaControlV1, fd: OwnedFd) {
        if !self.valid.load(Ordering::Acquire) {
            return;
        }
        let expected = self.gamma_size;
        let Some(lut) = read_lut(fd, expected) else {
            resource.post_error(Error::InvalidGamma as u32, "invalid gamma table");
            return;
        };
        let Some(output) = self.output.as_ref().and_then(WeakOutput::upgrade) else {
            self.invalidate(state, resource);
            return;
        };
        if let Err(err) = state.backend.set_output_gamma(&output, &lut) {
            warn!(output = output.name(), "setting gamma table failed: {err}");
            self.invalidate(state, resource);
            return;
        }
    }

    fn restore(&self, state: &mut State) {
        let was_valid = self.valid.swap(false, Ordering::AcqRel);
        if !was_valid {
            return;
        }
        let Some(output) = self.output.as_ref().and_then(WeakOutput::upgrade) else {
            return;
        };
        state.core.gamma_controls.remove(&output);
        if let Err(err) = state.backend.release_output_gamma(&output) {
            warn!(
                output = output.name(),
                "restoring gamma table failed: {err}"
            );
        }
    }

    fn invalidate(&self, state: &mut State, resource: &ZwlrGammaControlV1) {
        self.restore(state);
        resource.failed();
    }
}

/// Tell a client that its output disappeared and release the exclusive slot.
pub(crate) fn output_removed(core: &mut crate::core::Core, output: &Output) {
    if let Some(state) = core.gamma_controls.remove(output) {
        if let Some(data) = state.control.data::<GammaControlData>() {
            data.valid.store(false, Ordering::Release);
        }
        state.control.failed();
    }
}

fn read_lut(fd: OwnedFd, entries: usize) -> Option<GammaLut> {
    if entries == 0 || entries > crate::backend::MAX_GAMMA_SIZE {
        return None;
    }
    let values = entries.checked_mul(3)?.checked_mul(2)?;
    let file = std::fs::File::from(fd);
    // Reject pipes and other non-regular descriptors before reading. A client
    // can pass any fd it owns, and blocking on a pipe here would stall the
    // compositor's event loop indefinitely. The protocol requires exactly
    // three ramps of `entries` native-endian u16 values.
    let metadata = file.metadata().ok()?;
    if !metadata.file_type().is_file() || metadata.len() != values as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(values).ok()?;
    bytes.resize(values, 0);
    read_exact_at(&file, &mut bytes).ok()?;

    let channels = bytes.chunks_exact(entries * 2);
    let mut iter = channels.map(|channel| {
        return channel
            .chunks_exact(2)
            .map(|entry| return u16::from_ne_bytes([entry[0], entry[1]]))
            .collect::<Vec<_>>();
    });
    return Some(GammaLut {
        red: iter.next()?,
        green: iter.next()?,
        blue: iter.next()?,
    });
}

/// Read without changing the shared file offset of the client's descriptor.
fn read_exact_at(file: &std::fs::File, mut bytes: &mut [u8]) -> io::Result<()> {
    let mut offset = 0_u64;
    while !bytes.is_empty() {
        match file.read_at(bytes, offset)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            count => {
                offset += count as u64;
                bytes = &mut bytes[count..];
            }
        }
    }
    return Ok(());
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::io::{Seek, Write};
    use std::sync::atomic::AtomicUsize;

    use super::*;

    static NEXT_FILE: AtomicUsize = AtomicUsize::new(0);

    fn file_fd(bytes: &[u8]) -> OwnedFd {
        let number = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
        let temp_dir = std::path::Path::new("/tmp/opencode");
        let temp_dir = if temp_dir.is_dir() {
            temp_dir.to_path_buf()
        } else {
            std::env::temp_dir()
        };
        let path = temp_dir.join(format!("poly-gamma-test-{}-{number}", std::process::id()));
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("gamma test file can be created");
        file.write_all(bytes)
            .expect("gamma test file can be written");
        let fd: OwnedFd = file.into();
        std::fs::remove_file(path).expect("gamma test file can be unlinked");
        return fd;
    }

    fn ramp_bytes(values: &[u16]) -> Vec<u8> {
        return values
            .iter()
            .flat_map(|value| return value.to_ne_bytes())
            .collect();
    }

    #[test]
    fn reads_three_native_endian_ramps() {
        let mut bytes = ramp_bytes(&[1, 2]);
        bytes.extend(ramp_bytes(&[3, 4]));
        bytes.extend(ramp_bytes(&[5, 6]));
        let fd = file_fd(&bytes);
        let mut observer = std::fs::File::from(fd.try_clone().expect("gamma fd can be cloned"));
        let initial_position = observer.stream_position().expect("gamma fd has an offset");
        let lut = read_lut(fd, 2).expect("valid gamma table");
        assert_eq!(
            observer.stream_position().expect("gamma fd has an offset"),
            initial_position
        );
        assert_eq!(lut.red, [1, 2]);
        assert_eq!(lut.green, [3, 4]);
        assert_eq!(lut.blue, [5, 6]);
    }

    #[test]
    fn rejects_truncated_and_extra_data() {
        let bytes = ramp_bytes(&[1, 2, 3, 4, 5]);
        assert!(read_lut(file_fd(&bytes), 2).is_none());

        let mut bytes = ramp_bytes(&[1, 2, 3, 4, 5, 6]);
        bytes.push(0);
        assert!(read_lut(file_fd(&bytes), 2).is_none());

        assert!(read_lut(file_fd(&[]), 0).is_none());

        let pipe = std::os::unix::net::UnixStream::pair().expect("pipe can be created");
        assert!(read_lut(pipe.0.into(), 2).is_none());
    }
}
