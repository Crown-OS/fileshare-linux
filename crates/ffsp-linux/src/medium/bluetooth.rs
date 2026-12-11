use std::time::Duration;

use bluer::agent::{
    Agent, AgentHandle, AuthorizeService, ReqError, ReqResult, RequestConfirmation, RequestPinCode,
};
use bluer::rfcomm::{Profile, ProfileHandle, Role};
use bluer::{Adapter, Session, Uuid};
use ffsp_protocol::medium::{LaneChannel, LaneProfile, framed_channel};
use ffsp_protocol::wire::LaneId;
use futures_util::StreamExt;

use crate::error::{LinuxError, Result};

/// The RFCOMM service the phone connects to.
///
/// Android reaches a serial service by UUID rather than by channel number, so the channel is
/// left to BlueZ and published over SDP.
pub const SERVICE_UUID: Uuid = Uuid::from_u128(0x0000_FCF1_0000_1000_8000_0080_5F9B_34FB);

/// The RFCOMM channel the service record points at.
///
/// Fixed rather than auto-assigned so the record below can name it, and so a client whose SDP
/// cache is stale can still be told a channel to dial.
pub const SERVICE_CHANNEL: u16 = 23;

/// The SDP record BlueZ publishes for the service.
///
/// Registering a profile under a UUID BlueZ does not recognise does not, on its own, put a
/// discoverable record in the database — and a client then gets nothing back from its SDP
/// search, which Android reports as `read failed, socket might closed or timeout`. Spelling
/// the record out is what makes the service findable.
fn service_record() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" ?>
<record>
  <attribute id="0x0001">
    <sequence><uuid value="{uuid}" /></sequence>
  </attribute>
  <attribute id="0x0004">
    <sequence>
      <sequence><uuid value="0x0100" /></sequence>
      <sequence><uuid value="0x0003" /><uint8 value="0x{channel:02x}" /></sequence>
    </sequence>
  </attribute>
  <attribute id="0x0005">
    <sequence><uuid value="0x1002" /></sequence>
  </attribute>
  <attribute id="0x0009">
    <sequence><sequence><uuid value="0x1101" /><uint16 value="0x0100" /></sequence></sequence>
  </attribute>
  <attribute id="0x0100"><text value="CrownOS FileShare" /></attribute>
</record>
"#,
        uuid = SERVICE_UUID,
        channel = SERVICE_CHANNEL,
    )
}

/// Bluetooth, brought up without anyone touching a settings pane.
///
/// The rig owns pairing: it registers an agent that accepts, makes the adapter discoverable, and
/// publishes the service. Everything a person would otherwise do in a Bluetooth menu happens
/// here, because a benchmark that needs a person between runs is not a benchmark.
#[derive(Debug)]
pub struct BluetoothMedium {
    adapter: Adapter,
    profile: ProfileHandle,
    _agent: AgentHandle,
}

impl BluetoothMedium {
    pub async fn open(discoverable_for: Duration) -> Result<Self> {
        let session = Session::new().await?;
        let passkey = random_passkey()?;
        tracing::info!(
            "if the phone asks for a Bluetooth PIN or passkey, it is {passkey:06}; this changes \
             every run"
        );
        let agent = session.register_agent(pairing_agent(passkey)).await?;
        let adapter = session.default_adapter().await?;

        adapter.set_powered(true).await?;
        adapter.set_pairable(true).await?;
        adapter
            .set_discoverable_timeout(discoverable_for.as_secs().try_into().unwrap_or(0))
            .await?;
        adapter.set_discoverable(true).await?;

        let profile = session
            .register_profile(Profile {
                uuid: SERVICE_UUID,
                name: Some("CrownOS FileShare".to_owned()),
                role: Some(Role::Server),
                channel: Some(SERVICE_CHANNEL),
                // Only a paired, encrypted link reaches the service. The phone pairs on its first
                // connection, which is a secure RFCOMM connection on Android anyway.
                require_authentication: Some(true),
                require_authorization: Some(false),
                auto_connect: Some(true),
                service_record: Some(service_record()),
                ..Default::default()
            })
            .await?;

        Ok(Self {
            adapter,
            profile,
            _agent: agent,
        })
    }

    pub fn adapter_name(&self) -> &str {
        self.adapter.name()
    }

    pub async fn address(&self) -> Result<bluer::Address> {
        Ok(self.adapter.address().await?)
    }

    /// Waits for the phone to connect to the published service.
    ///
    /// This end only ever accepts: the phone dials out, because a phone cannot publish a
    /// service a laptop can find reliably. Nothing happens until the app is open, so the wait
    /// says so rather than sitting silent.
    pub async fn accept(&mut self) -> Result<(LaneChannel, bluer::Address)> {
        let request = loop {
            let waiting = tokio::time::sleep(std::time::Duration::from_secs(10));
            tokio::pin!(waiting);
            tokio::select! {
                request = self.profile.next() => {
                    break request.ok_or(LinuxError::NoBluetoothAdapter)?;
                }
                () = &mut waiting => {
                    tracing::info!(
                        "still waiting — open FileShare on the phone; this end only accepts"
                    );
                }
            }
        };
        let address = request.device();
        let stream = request.accept()?;
        Ok((
            framed_channel(LaneId::HANDSHAKE, LaneProfile::BLUETOOTH_CLASSIC, stream),
            address,
        ))
    }

    /// Whether this machine has a powered adapter at all.
    pub async fn is_available() -> bool {
        let Ok(session) = Session::new().await else {
            return false;
        };
        session.default_adapter().await.is_ok()
    }
}

/// The agent that answers pairing requests while the rig waits for the phone.
///
/// It used to say yes to everything, as the system's default agent, with a fixed PIN of 000000.
/// That let anyone in range pair with this computer for any service while the rig ran, a
/// keyboard included. Now it is not the default agent, so a desktop that has its own pairing
/// dialog keeps it; the PIN and passkey are random for each run and printed for the person to
/// type; and it authorizes this rig's own service and nothing else.
///
/// Numeric comparison is still accepted without a prompt, because a benchmark is often driven
/// over SSH where nobody would see one. The passkey is logged so it can be compared, and the
/// FFSP handshake above this still has to be confirmed by its own code before anything is
/// trusted.
fn pairing_agent(passkey: u32) -> Agent {
    let pin = format!("{passkey:06}");
    Agent {
        request_default: false,
        request_pin_code: Some(Box::new(move |request: RequestPinCode| {
            let pin = pin.clone();
            Box::pin(async move {
                tracing::info!(device = %request.device, "Bluetooth pairing asked for the PIN");
                ReqResult::Ok(pin)
            })
        })),
        display_pin_code: Some(Box::new(|request| {
            Box::pin(async move {
                tracing::info!(device = %request.device, pin = %request.pincode, "Bluetooth PIN");
                ReqResult::Ok(())
            })
        })),
        request_passkey: Some(Box::new(move |request| {
            Box::pin(async move {
                tracing::info!(device = %request.device, "Bluetooth pairing asked for the passkey");
                ReqResult::Ok(passkey)
            })
        })),
        display_passkey: Some(Box::new(|request| {
            Box::pin(async move {
                tracing::info!(
                    device = %request.device,
                    passkey = format!("{:06}", request.passkey),
                    "Bluetooth passkey"
                );
                ReqResult::Ok(())
            })
        })),
        request_confirmation: Some(Box::new(|request: RequestConfirmation| {
            Box::pin(async move {
                tracing::info!(
                    device = %request.device,
                    passkey = format!("{:06}", request.passkey),
                    "Bluetooth pairing: check the phone shows this passkey"
                );
                ReqResult::Ok(())
            })
        })),
        request_authorization: Some(Box::new(|request| {
            Box::pin(async move {
                tracing::info!(device = %request.device, "Bluetooth pairing without a code");
                ReqResult::Ok(())
            })
        })),
        authorize_service: Some(Box::new(|request: AuthorizeService| {
            Box::pin(async move { authorize(request.service) })
        })),
        ..Default::default()
    }
}

/// Only this rig's own service is authorized; a keyboard, an audio sink or a file push is not.
fn authorize(service: Uuid) -> ReqResult<()> {
    if service == SERVICE_UUID {
        ReqResult::Ok(())
    } else {
        tracing::warn!(%service, "refused a Bluetooth service this rig does not offer");
        Err(ReqError::Rejected)
    }
}

/// Six random digits, from the kernel.
fn random_passkey() -> Result<u32> {
    use std::io::Read;
    let mut bytes = [0u8; 4];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes) % 1_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_rigs_own_service_is_authorized() {
        assert!(authorize(SERVICE_UUID).is_ok());
        // Human Interface Device: what a malicious keyboard would ask for.
        let hid = Uuid::from_u128(0x0000_1124_0000_1000_8000_0080_5F9B_34FB);
        assert!(authorize(hid).is_err());
    }

    #[test]
    fn the_passkey_has_six_digits_and_changes() -> Result<()> {
        let passkeys = (0..8)
            .map(|_| random_passkey())
            .collect::<Result<Vec<u32>>>()?;
        assert!(passkeys.iter().all(|passkey| *passkey < 1_000_000));
        assert!(
            passkeys
                .iter()
                .any(|passkey| Some(passkey) != passkeys.first())
        );
        Ok(())
    }
}
