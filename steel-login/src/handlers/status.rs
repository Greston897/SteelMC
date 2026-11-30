//! Status state packet handlers (server list ping).

use base64::{Engine as _, prelude::BASE64_STANDARD};
use steel_protocol::packets::{
    common::{CPongResponse, SPingRequest},
    status::{CStatusResponse, Players, Sample, Status, Version},
};
use steel_registry::packets::CURRENT_MC_PROTOCOL;
use steel_utils::MC_VERSION;

use crate::tcp_client::JavaTcpClient;

impl JavaTcpClient {
    /// Handles a status request from the client.
    pub async fn handle_status_request(&self) {
        let res_packet = CStatusResponse::new(Status {
            description: self.server.config.motd.clone(),
            players: Some(Players {
                max: self.server.config.max_players.cast_signed(),
                online: self.server.player_count() as i32,
                sample: self
                    .server
                    .player_sample()
                    .into_iter()
                    .map(|(name, id)| Sample { name, id })
                    .collect(),
            }),
            enforces_secure_chat: self.server.enforces_secure_chat(),
            favicon: self
                .server
                .cached_favicon_png()
                .map(|bytes| encode_favicon_data_uri(bytes)),
            version: Some(Version {
                name: MC_VERSION,
                protocol: CURRENT_MC_PROTOCOL,
            }),
        });
        self.send_bare_packet_now(res_packet).await;
    }

    /// Handles a ping request from the client.
    pub async fn handle_ping_request(&self, packet: SPingRequest) {
        self.send_bare_packet_now(CPongResponse::new(packet.time))
            .await;
        self.close();
    }
}

/// Formats cached raw PNG bytes into a status-ping `data:image/png;base64,...` URI.
fn encode_favicon_data_uri(icon: &[u8]) -> String {
    const ICON_PREFIX: &str = "data:image/png;base64,";
    let cap = ICON_PREFIX.len() + icon.len().div_ceil(3) * 4;
    let mut out = String::with_capacity(cap);
    out.push_str(ICON_PREFIX);
    BASE64_STANDARD.encode_string(icon, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use base64::{Engine as _, prelude::BASE64_STANDARD};

    use super::encode_favicon_data_uri;

    #[test]
    fn encode_favicon_data_uri_produces_valid_png_data_uri_across_padding_sizes() {
        assert_eq!(encode_favicon_data_uri(&[]), "data:image/png;base64,");

        let png_sig: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        for len in 1..=png_sig.len() {
            let slice = &png_sig[..len];
            let uri = encode_favicon_data_uri(slice);
            let encoded = uri
                .strip_prefix("data:image/png;base64,")
                .expect("favicon must start with PNG data URI prefix");
            let decoded = BASE64_STANDARD
                .decode(encoded)
                .expect("base64 body must decode");
            assert_eq!(decoded.as_slice(), slice);
        }
    }
}
