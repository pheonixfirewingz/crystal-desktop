//! `wl_shm`, `wl_shm_pool`, and `wl_buffer` requests.

use super::{
    Buffer, MAX_BUFFER_BYTES, Object, ensure_descriptor_room, ensure_new_id, error, protocol_error,
    protocol_error_code,
};
use crystal_wayland::{Connection, Message, Reader};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::sync::Arc;

pub(super) fn dispatch(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
) -> io::Result<()> {
    let object = objects
        .get_mut(&message.sender_id)
        .ok_or_else(|| protocol_error("request for unknown object"))?;
    match object {
        Object::Shm { version } => match (message.opcode, *version) {
            (0, _) => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let size = reader.int()?;
                ensure_new_id(objects, id)?;
                ensure_descriptor_room(objects)?;
                if size <= 0 || size as usize > MAX_BUFFER_BYTES {
                    return Err(protocol_error_code(
                        error::SHM_INVALID_STRIDE,
                        "invalid SHM pool size",
                    ));
                }
                let fd = message.fds.pop().ok_or_else(|| {
                    protocol_error_code(error::SHM_INVALID_FD, "SHM pool missing fd")
                })?;
                connection.register_interface(id, "wl_shm_pool");
                objects.insert(
                    id,
                    Object::Pool {
                        file: Arc::new(File::from(fd)),
                        size: size as usize,
                    },
                );
            }
            (1, version) if version >= 2 => {
                objects.remove(&message.sender_id);
                connection.unregister_interface(message.sender_id);
            }
            _ => return Err(protocol_error("invalid wl_shm opcode")),
        },
        Object::Pool { file, size } => match message.opcode {
            0 => {
                let pool_file = Arc::clone(file);
                let pool_size = *size;
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let offset = reader.int()?;
                let width = reader.int()?;
                let height = reader.int()?;
                let stride = reader.int()?;
                let format = reader.uint()?;
                ensure_new_id(objects, id)?;
                ensure_descriptor_room(objects)?;
                // 64-bit: `width * 4` must not wrap to pass a short stride.
                if format > 1 {
                    return Err(protocol_error_code(
                        error::SHM_INVALID_FORMAT,
                        "unsupported SHM format",
                    ));
                }
                if offset < 0
                    || width <= 0
                    || height <= 0
                    || i64::from(stride) < i64::from(width) * 4
                {
                    return Err(protocol_error_code(
                        error::SHM_INVALID_STRIDE,
                        "invalid SHM buffer geometry",
                    ));
                }
                let bytes = (height as usize)
                    .checked_mul(stride as usize)
                    .and_then(|n| n.checked_add(offset as usize))
                    .ok_or_else(|| {
                        protocol_error_code(error::SHM_INVALID_STRIDE, "SHM bounds overflow")
                    })?;
                if bytes > pool_size || bytes > MAX_BUFFER_BYTES {
                    return Err(protocol_error_code(
                        error::SHM_INVALID_STRIDE,
                        "SHM buffer outside pool",
                    ));
                }
                connection.register_interface(id, "wl_buffer");
                objects.insert(
                    id,
                    Object::Buffer(Buffer {
                        file: pool_file,
                        offset: offset as usize,
                        width: width as u32,
                        height: height as u32,
                        stride: stride as usize,
                        size: bytes - offset as usize,
                        argb: format == 0,
                    }),
                );
            }
            1 => {
                objects.remove(&message.sender_id);
            }
            2 => {
                // Pools only grow. Buffers read the pool with positioned I/O,
                // so existing buffers stay valid and new ones may use the
                // larger bound.
                let new_size = Reader::new(&message.body).int()?;
                if new_size < 0 || (new_size as usize) < *size {
                    return Err(protocol_error_code(
                        error::SHM_INVALID_STRIDE,
                        "SHM pool can only grow",
                    ));
                }
                if new_size as usize > MAX_BUFFER_BYTES {
                    return Err(protocol_error_code(
                        error::SHM_INVALID_STRIDE,
                        "invalid SHM pool size",
                    ));
                }
                *size = new_size as usize;
            }
            _ => return Err(protocol_error("invalid wl_shm_pool opcode")),
        },
        Object::Buffer(_) | Object::SinglePixelBuffer { .. } => {
            if message.opcode == 0 {
                objects.remove(&message.sender_id);
            } else {
                return Err(protocol_error("invalid wl_buffer opcode"));
            }
        }
        _ => unreachable!("dispatch routes only these objects here"),
    }
    Ok(())
}
