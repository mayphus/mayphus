//! Pure SIP/SDP message parser, builder, and LAN IP validation helpers.

use crate::codec::G711Codec;
use std::net::{IpAddr, Ipv4Addr};

pub(crate) fn is_allowed_sip_ip(ip: IpAddr, allow_non_lan: bool) -> bool {
    if allow_non_lan {
        return true;
    }
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_loopback(),
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SipMessage {
    pub(crate) method: Option<String>,
    pub(crate) request_uri: Option<String>,
    pub(crate) status_code: Option<u16>,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: String,
}

impl SipMessage {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let (head, body) = if let Some(idx) = raw.find("\r\n\r\n") {
            (&raw[..idx], &raw[idx + 4..])
        } else if let Some(idx) = raw.find("\n\n") {
            (&raw[..idx], &raw[idx + 2..])
        } else {
            (raw, "")
        };
        let mut lines = head.lines();
        let start_line = lines.next()?.trim_end_matches('\r').to_string();
        if start_line.is_empty() {
            return None;
        }
        let mut parts = start_line.split_whitespace();
        let first = parts.next()?;
        let (method, request_uri, status_code) = if first.starts_with("SIP/") {
            let code = parts.next()?.parse::<u16>().ok()?;
            (None, None, Some(code))
        } else {
            let uri = parts.next()?.to_string();
            (Some(first.to_ascii_uppercase()), Some(uri), None)
        };
        let mut headers = Vec::new();
        for line in lines {
            let line = line.trim_end_matches('\r');
            if let Some((k, v)) = line.split_once(':') {
                headers.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
        Some(Self {
            method,
            request_uri,
            status_code,
            headers,
            body: body.to_string(),
        })
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        let short = match name.to_ascii_lowercase().as_str() {
            "via" => "v",
            "from" => "f",
            "to" => "t",
            "call-id" => "i",
            "contact" => "m",
            "content-type" => "c",
            "content-length" => "l",
            _ => "",
        };
        self.headers
            .iter()
            .find(|(k, _)| {
                k.eq_ignore_ascii_case(name) || (!short.is_empty() && k.eq_ignore_ascii_case(short))
            })
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn headers_named(&self, name: &str) -> Vec<&str> {
        let short = if name.eq_ignore_ascii_case("via") {
            "v"
        } else {
            ""
        };
        self.headers
            .iter()
            .filter(|(k, _)| {
                k.eq_ignore_ascii_case(name) || (!short.is_empty() && k.eq_ignore_ascii_case(short))
            })
            .map(|(_, v)| v.as_str())
            .collect()
    }

    pub(crate) fn cseq_num_and_method(&self) -> Option<(u32, String)> {
        let cseq = self.header("CSeq")?;
        let mut parts = cseq.split_whitespace();
        let num = parts.next()?.parse::<u32>().ok()?;
        let method = parts.next()?.to_ascii_uppercase();
        Some((num, method))
    }
}

pub(crate) fn extract_uri_angle_or_raw(value: &str) -> String {
    let trimmed = value.trim();
    if let (Some(s), Some(e)) = (trimmed.find('<'), trimmed.find('>')) {
        if e > s + 1 {
            return trimmed[s + 1..e].trim().to_string();
        }
    }
    trimmed
        .split(';')
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

pub(crate) fn extract_sip_user(uri: &str) -> String {
    let no_scheme = uri
        .strip_prefix("sip:")
        .or_else(|| uri.strip_prefix("sips:"))
        .or_else(|| uri.strip_prefix("SIP:"))
        .unwrap_or(uri);
    if let Some((user, _)) = no_scheme.split_once('@') {
        user.trim().to_string()
    } else {
        String::new()
    }
}

pub(crate) fn extract_param<'a>(header_val: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=");
    for part in header_val.split(';').skip(1) {
        let p = part.trim();
        if p.len() >= needle.len() && p[..needle.len()].eq_ignore_ascii_case(&needle) {
            return Some(p[needle.len()..].trim().trim_matches('"'));
        }
    }
    None
}

pub(crate) fn ensure_tag(header_val: &str, tag: &str) -> String {
    if extract_param(header_val, "tag").is_some() {
        header_val.to_string()
    } else {
        format!("{header_val};tag={tag}")
    }
}

pub(crate) fn parse_register_expires(msg: &SipMessage) -> u64 {
    if let Some(contact) = msg.header("Contact") {
        if let Some(exp) = extract_param(contact, "expires").and_then(|s| s.parse::<u64>().ok()) {
            return exp;
        }
    }
    msg.header("Expires")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(3600)
}

pub(crate) fn parse_sdp_audio(sdp: &str) -> Option<(Ipv4Addr, u16, G711Codec)> {
    let mut ip: Option<Ipv4Addr> = None;
    let mut port: Option<u16> = None;
    let mut codec: Option<G711Codec> = None;
    for raw_line in sdp.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("c=IN IP4 ") {
            if let Ok(parsed) = rest.trim().parse::<Ipv4Addr>() {
                ip = Some(parsed);
            }
        } else if let Some(rest) = line.strip_prefix("m=audio ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() >= 3 {
                port = parts[0].parse::<u16>().ok();
                for pt in &parts[2..] {
                    match *pt {
                        "0" => {
                            codec = Some(G711Codec::Pcmu);
                            break;
                        }
                        "8" if codec.is_none() => {
                            codec = Some(G711Codec::Pcma);
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    Some((ip?, port?, codec?))
}

pub(crate) fn build_sdp(adv_ip: &str, rtp_port: u16, codecs: &[G711Codec]) -> String {
    let pts: Vec<String> = codecs.iter().map(|c| c.payload_type().to_string()).collect();
    let mut out = format!(
        "v=0\r\n\
         o=mayphus 1 1 IN IP4 {adv_ip}\r\n\
         s=Mayphus\r\n\
         c=IN IP4 {adv_ip}\r\n\
         t=0 0\r\n\
         m=audio {rtp_port} RTP/AVP {}\r\n",
        pts.join(" ")
    );
    for c in codecs {
        out.push_str(&format!(
            "a=rtpmap:{} {}/8000\r\n",
            c.payload_type(),
            c.sdp_name()
        ));
    }
    out.push_str("a=ptime:20\r\na=sendrecv\r\n");
    out
}

pub(crate) fn build_response(
    req: &SipMessage,
    code: u16,
    reason: &str,
    to_tag: Option<&str>,
    contact: Option<&str>,
    sdp_body: Option<&str>,
) -> String {
    let mut out = format!("SIP/2.0 {code} {reason}\r\n");
    for via in req.headers_named("Via") {
        out.push_str(&format!("Via: {via}\r\n"));
    }
    if let Some(from) = req.header("From") {
        out.push_str(&format!("From: {from}\r\n"));
    }
    if let Some(to) = req.header("To") {
        let to_line = match to_tag {
            Some(tag) => ensure_tag(to, tag),
            None => to.to_string(),
        };
        out.push_str(&format!("To: {to_line}\r\n"));
    }
    if let Some(cid) = req.header("Call-ID") {
        out.push_str(&format!("Call-ID: {cid}\r\n"));
    }
    if let Some(cseq) = req.header("CSeq") {
        out.push_str(&format!("CSeq: {cseq}\r\n"));
    }
    if let Some(c) = contact {
        out.push_str(&format!("Contact: {c}\r\n"));
    }
    out.push_str("User-Agent: mayphus-sip/0.1\r\n");
    if let Some(body) = sdp_body {
        out.push_str("Content-Type: application/sdp\r\n");
        out.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    } else {
        out.push_str("Content-Length: 0\r\n\r\n");
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_request(
    method: &str,
    request_uri: &str,
    via_branch: &str,
    adv_ip: &str,
    adv_port: u16,
    from_hdr: &str,
    to_hdr: &str,
    call_id: &str,
    cseq: u32,
    contact: Option<&str>,
    sdp_body: Option<&str>,
) -> String {
    let mut out = format!("{method} {request_uri} SIP/2.0\r\n");
    out.push_str(&format!(
        "Via: SIP/2.0/UDP {adv_ip}:{adv_port};rport;branch={via_branch}\r\n"
    ));
    out.push_str("Max-Forwards: 70\r\n");
    out.push_str(&format!("From: {from_hdr}\r\n"));
    out.push_str(&format!("To: {to_hdr}\r\n"));
    out.push_str(&format!("Call-ID: {call_id}\r\n"));
    out.push_str(&format!("CSeq: {cseq} {method}\r\n"));
    if let Some(c) = contact {
        out.push_str(&format!("Contact: {c}\r\n"));
    }
    out.push_str("User-Agent: mayphus-sip/0.1\r\n");
    if let Some(body) = sdp_body {
        out.push_str("Content-Type: application/sdp\r\n");
        out.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    } else {
        out.push_str("Content-Length: 0\r\n\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_ip_filter_allows_private_and_blocks_public() {
        assert!(is_allowed_sip_ip("127.0.0.1".parse().unwrap(), false));
        assert!(is_allowed_sip_ip("192.168.1.50".parse().unwrap(), false));
        assert!(is_allowed_sip_ip("10.0.0.5".parse().unwrap(), false));
        assert!(is_allowed_sip_ip("172.16.0.9".parse().unwrap(), false));
        assert!(!is_allowed_sip_ip("8.8.8.8".parse().unwrap(), false));
        assert!(is_allowed_sip_ip("8.8.8.8".parse().unwrap(), true));
    }

    #[test]
    fn sdp_build_and_parse_roundtrip() {
        let sdp_u = build_sdp("192.168.1.10", 40000, &[G711Codec::Pcmu, G711Codec::Pcma]);
        assert_eq!(
            parse_sdp_audio(&sdp_u),
            Some((Ipv4Addr::new(192, 168, 1, 10), 40000, G711Codec::Pcmu))
        );

        let sdp_a = build_sdp("127.0.0.1", 50120, &[G711Codec::Pcma]);
        assert_eq!(
            parse_sdp_audio(&sdp_a),
            Some((Ipv4Addr::new(127, 0, 0, 1), 50120, G711Codec::Pcma))
        );

        assert_eq!(
            parse_sdp_audio("v=0\r\nc=IN IP4 1.2.3.4\r\nm=audio 9000 RTP/AVP 18\r\n"),
            None
        );
    }

    #[test]
    fn sip_header_and_contact_parsing() {
        let raw = "REGISTER sip:192.168.1.10 SIP/2.0\r\n\
                   Via: SIP/2.0/UDP 192.168.1.50:5060;branch=z9hG4bK123\r\n\
                   From: <sip:1001@192.168.1.10>;tag=abc\r\n\
                   To: <sip:1001@192.168.1.10>\r\n\
                   Call-ID: reg-1@phone\r\n\
                   CSeq: 1 REGISTER\r\n\
                   Contact: <sip:1001@192.168.1.50:5060>;expires=120\r\n\
                   Content-Length: 0\r\n\r\n";
        let msg = SipMessage::parse(raw).unwrap();
        assert_eq!(msg.method.as_deref(), Some("REGISTER"));
        assert_eq!(parse_register_expires(&msg), 120);
        let uri = extract_uri_angle_or_raw(msg.header("Contact").unwrap());
        assert_eq!(uri, "sip:1001@192.168.1.50:5060");
        assert_eq!(extract_sip_user(&uri), "1001");
    }
}
