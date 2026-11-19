use super::*;
use crystal_sys::fd::BorrowedFd;

const BLUEZ: &str = "org.bluez";
const DBUS: &str = "org.freedesktop.DBus";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
const BATTERY: &str = "org.bluez.Battery1";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const OBJECT_MANAGER: &str = "org.freedesktop.DBus.ObjectManager";
const MAX_MESSAGE: usize = 256 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BluetoothDevice {
    pub path: String,
    pub name: String,
    pub kind: String,
    pub connected: bool,
    pub battery: Option<u8>,
}

pub struct Bluetooth {
    stream: UnixStream,
    received: Vec<u8>,
    serial: u32,
    snapshot: Option<u32>,
    refresh_pending: bool,
    adapter: Option<(String, bool)>,
    enabled: bool,
    requested_power: Option<bool>,
    discovering: bool,
    pub devices: Vec<BluetoothDevice>,
    pub error: Option<String>,
}

impl AsFd for Bluetooth {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }
}

impl Bluetooth {
    pub fn open(enabled: bool) -> io::Result<Self> {
        let path = std::env::var("DBUS_SYSTEM_BUS_ADDRESS").ok().map_or_else(
            || Ok("/run/dbus/system_bus_socket".into()),
            |address| session_bus_path(&address),
        )?;
        let stream = UnixStream::connect(path)?;
        authenticate(&stream)?;
        stream.set_nonblocking(true)?;
        let mut this = Self {
            stream,
            received: Vec::new(),
            serial: 1,
            snapshot: None,
            refresh_pending: false,
            adapter: None,
            enabled,
            requested_power: None,
            discovering: false,
            devices: Vec::new(),
            error: None,
        };
        this.send(DBUS, "/org/freedesktop/DBus", DBUS, "Hello", "", &[])?;
        let mut rule = Vec::new();
        put_string(&mut rule, "type='signal',sender='org.bluez'");
        this.send(DBUS, "/org/freedesktop/DBus", DBUS, "AddMatch", "s", &rule)?;
        this.refresh()?;
        Ok(this)
    }

    pub fn set_enabled(&mut self, enabled: bool) -> io::Result<()> {
        if self.enabled != enabled {
            self.enabled = enabled;
            self.requested_power = Some(enabled);
            self.sync_adapter()?;
        }
        Ok(())
    }

    fn sync_adapter(&mut self) -> io::Result<()> {
        let Some((path, powered)) = self.adapter.clone() else {
            return Ok(());
        };
        if self.discovering && (!powered || !self.enabled) {
            self.discovering = false;
            if powered {
                self.send(BLUEZ, &path, ADAPTER, "StopDiscovery", "", &[])?;
            }
        }
        if let Some(power) = self
            .requested_power
            .take()
            .filter(|power| *power != powered)
        {
            let mut body = Vec::new();
            put_string(&mut body, ADAPTER);
            put_string(&mut body, "Powered");
            put_signature(&mut body, "b");
            put_u32(&mut body, 4, u32::from(power));
            self.send(BLUEZ, &path, PROPERTIES, "Set", "ssv", &body)?;
        } else if self.enabled && powered && !self.discovering {
            self.send(BLUEZ, &path, ADAPTER, "StartDiscovery", "", &[])?;
            self.discovering = true;
        }
        Ok(())
    }

    fn send(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        body: &[u8],
    ) -> io::Result<u32> {
        let serial = self.serial;
        self.serial = self.serial.wrapping_add(1).max(1);
        let mut writer = &self.stream;
        writer.write_all(&method(
            serial,
            path,
            interface,
            member,
            destination,
            signature,
            body,
        ))?;
        Ok(serial)
    }

    fn refresh(&mut self) -> io::Result<()> {
        if self.snapshot.is_none() {
            self.snapshot =
                Some(self.send(BLUEZ, "/", OBJECT_MANAGER, "GetManagedObjects", "", &[])?);
        } else {
            self.refresh_pending = true;
        }
        Ok(())
    }

    pub fn toggle_device(&mut self, path: &str) -> io::Result<()> {
        let device = self
            .devices
            .iter()
            .find(|d| d.path == path)
            .ok_or_else(|| io::Error::other("Bluetooth device is no longer available"))?;
        let member = if device.connected {
            "Disconnect"
        } else {
            "Connect"
        };
        self.send(BLUEZ, path, DEVICE, member, "", &[])?;
        Ok(())
    }

    pub fn ready(&mut self) -> io::Result<bool> {
        let mut changed = false;
        let mut chunk = [0; 8192];
        for _ in 0..32 {
            let count = match (&self.stream).read(&mut chunk) {
                Ok(0) => return Err(io::Error::other("The system bus disconnected")),
                Ok(count) => count,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            self.received.extend_from_slice(&chunk[..count]);
            let mut offset = 0;
            while self.received.len() - offset >= 16 {
                let rest = &self.received[offset..];
                let fields = read_u32(rest, 12)? as usize;
                let body = read_u32(rest, 4)? as usize;
                let end = 16 + align_offset(fields, 8) + body;
                if rest[0] != b'l' || end > MAX_MESSAGE {
                    return Err(io::Error::other("Invalid BlueZ message"));
                }
                if rest.len() < end {
                    break;
                }
                let message = read_message(&mut &rest[..end])?;
                offset += end;
                changed |= self.handle(message)?;
            }
            self.received.drain(..offset);
        }
        Ok(changed)
    }

    fn handle(&mut self, message: Message) -> io::Result<bool> {
        if message.kind == SIGNAL {
            let relevant = match message.text(FIELD_MEMBER) {
                Some("InterfacesAdded" | "InterfacesRemoved") => true,
                Some("PropertiesChanged") => {
                    let mut body = BodyReader::new(&message.body);
                    let interface = body.string()?;
                    matches!(interface, ADAPTER | DEVICE | BATTERY)
                }
                _ => false,
            };
            self.refresh_pending |= relevant;
            return Ok(false);
        }
        if self.snapshot.is_some() && self.snapshot == message.uint(FIELD_REPLY_SERIAL) {
            self.snapshot = None;
            if message.kind == ERROR {
                self.error = Some("BlueZ service unavailable".into());
                return Ok(true);
            }
            let (adapter, devices) = managed_objects(&message.body)?;
            if self.adapter.as_ref().map(|a| &a.0) != adapter.as_ref().map(|a| &a.0) {
                self.discovering = false;
            }
            let changed = self.devices != devices || self.adapter != adapter;
            self.adapter = adapter;
            self.sync_adapter()?;
            self.devices = devices;
            return Ok(changed);
        }
        if message.kind == ERROR {
            self.error = Some(
                message
                    .text(FIELD_ERROR_NAME)
                    .unwrap_or("Bluetooth request failed")
                    .into(),
            );
            return Ok(true);
        }
        Ok(false)
    }

    pub fn flush_refresh(&mut self) -> io::Result<()> {
        if self.refresh_pending && self.snapshot.is_none() {
            self.refresh_pending = false;
            self.refresh()?;
        }
        Ok(())
    }
}

// BlueZ discovery is scoped to the lifetime of this bus connection.
type ManagedObjects = (Option<(String, bool)>, Vec<BluetoothDevice>);

fn managed_objects(bytes: &[u8]) -> io::Result<ManagedObjects> {
    let mut body = BodyReader::new(bytes);
    let end = array_end(&mut body, 8)?;
    let mut adapter = None;
    let mut devices = Vec::new();
    while body.offset < end {
        body.offset = align_offset(body.offset, 8);
        let path = body.string()?;
        let interfaces = array_end(&mut body, 8)?;
        let mut device = BluetoothDevice::default();
        let mut is_device = false;
        while body.offset < interfaces {
            body.offset = align_offset(body.offset, 8);
            let interface = body.string()?;
            if interface == ADAPTER && adapter.is_none() {
                adapter = Some((path.into(), false));
            }
            is_device |= interface == DEVICE;
            let properties = array_end(&mut body, 8)?;
            while body.offset < properties {
                body.offset = align_offset(body.offset, 8);
                let name = body.string()?;
                let ty = signature(&mut body)?;
                match (interface, name, ty) {
                    (ADAPTER, "Powered", "b") => {
                        let powered = body.uint()? != 0;
                        if let Some((_, state)) =
                            adapter.as_mut().filter(|(first, _)| first == path)
                        {
                            *state = powered;
                        }
                    }
                    (DEVICE, "Alias", "s") => {
                        device.name = body.string()?.chars().take(128).collect()
                    }
                    (DEVICE, "Icon", "s") => {
                        device.kind = body.string()?.chars().take(64).collect()
                    }
                    (DEVICE, "Connected", "b") => device.connected = body.uint()? != 0,
                    (BATTERY, "Percentage", "y") => {
                        device.battery = Some(*body.bytes.get(body.offset).ok_or_else(short)?);
                        body.offset += 1;
                    }
                    _ => skip_variant(&mut body, ty)?,
                }
                if body.offset > properties {
                    return Err(short());
                }
            }
            if body.offset > interfaces {
                return Err(short());
            }
        }
        if is_device && devices.len() < 64 {
            device.path = path.into();
            if device.name.is_empty() {
                device.name = "Bluetooth device".into();
            }
            devices.push(device);
        }
    }
    if body.offset != end {
        return Err(short());
    }
    devices.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((adapter, devices))
}

fn signature<'a>(body: &mut BodyReader<'a>) -> io::Result<&'a str> {
    let len = *body.bytes.get(body.offset).ok_or_else(short)? as usize;
    body.offset += 1;
    let end = body.offset + len;
    let text = read_text(body.bytes, body.offset, len)?;
    if body.bytes.get(end) != Some(&0) {
        return Err(short());
    }
    body.offset = end + 1;
    Ok(text)
}

fn array_end(body: &mut BodyReader<'_>, alignment: usize) -> io::Result<usize> {
    let len = body.uint()? as usize;
    body.offset = align_offset(body.offset, alignment);
    let end = body.offset + len;
    if end > body.bytes.len() {
        return Err(short());
    }
    Ok(end)
}

fn alignment(ty: u8) -> io::Result<usize> {
    match ty {
        b'y' | b'g' | b'v' => Ok(1),
        b'n' | b'q' => Ok(2),
        b'b' | b'i' | b'u' | b's' | b'o' | b'a' | b'h' => Ok(4),
        b'x' | b't' | b'd' | b'(' | b'{' => Ok(8),
        _ => Err(io::Error::other("Unknown BlueZ property type")),
    }
}

fn skip_variant(body: &mut BodyReader<'_>, ty: &str) -> io::Result<()> {
    let code = *ty.as_bytes().first().ok_or_else(short)?;
    match code {
        b'a' => {
            body.offset = array_end(body, alignment(*ty.as_bytes().get(1).ok_or_else(short)?)?)?
        }
        b's' | b'o' => {
            body.string()?;
        }
        b'g' => {
            signature(body)?;
        }
        b'y' | b'n' | b'q' | b'b' | b'i' | b'u' | b'h' | b'x' | b't' | b'd' => {
            let alignment = alignment(code)?;
            body.offset = align_offset(body.offset, alignment) + alignment;
        }
        _ => return Err(io::Error::other("Unsupported BlueZ property type")),
    }
    Ok(())
}
