//! DPI atlatma dönüşümleri.
//!
//! HTTPS: TLS ClientHello'yu taşıyan ilk kaydı, SNI'deki ikinci seviye alan
//! adının ortasından ikiye bölüp iki ayrı TLS kaydı olarak gönderir
//! (tpws `--tlsrec=midsld` ile aynı yöntem). Sunucu iki kaydı sorunsuz
//! birleştirir; kayıtları birleştirmeyen DPI ise alan adını göremez.
//!
//! HTTP: `Host:` başlığını `hoSt:` yapar (tpws `--hostspell=hoSt`).

const TLS_HANDSHAKE: u8 = 0x16;
const HS_CLIENT_HELLO: u8 = 0x01;
const EXT_SERVER_NAME: u16 = 0x0000;

/// Tam bir TLS kaydının (5 baytlık başlık dahil) uzunluğu; başlık yoksa None.
pub fn tls_record_len(buf: &[u8]) -> Option<usize> {
    if buf.len() < 5 || buf[0] != TLS_HANDSHAKE {
        return None;
    }
    Some(5 + u16::from_be_bytes([buf[3], buf[4]]) as usize)
}

/// ClientHello içeren bir TLS kaydında SNI alan adının kayıt içindeki
/// konumunu ve uzunluğunu bulur.
pub fn find_sni(rec: &[u8]) -> Option<(usize, usize)> {
    let rec_len = tls_record_len(rec)?;
    if rec.len() < rec_len || rec.get(5)? != &HS_CLIENT_HELLO {
        return None;
    }
    let rec = &rec[..rec_len];
    // 5: kayıt başlığı, 4: el sıkışma başlığı, 2: sürüm, 32: random
    let mut p = 5 + 4 + 2 + 32;
    let sid_len = *rec.get(p)? as usize;
    p += 1 + sid_len;
    let cs_len = u16::from_be_bytes([*rec.get(p)?, *rec.get(p + 1)?]) as usize;
    p += 2 + cs_len;
    let comp_len = *rec.get(p)? as usize;
    p += 1 + comp_len;
    let ext_total = u16::from_be_bytes([*rec.get(p)?, *rec.get(p + 1)?]) as usize;
    p += 2;
    let ext_end = (p + ext_total).min(rec.len());
    while p + 4 <= ext_end {
        let ty = u16::from_be_bytes([rec[p], rec[p + 1]]);
        let len = u16::from_be_bytes([rec[p + 2], rec[p + 3]]) as usize;
        let data = p + 4;
        if ty == EXT_SERVER_NAME {
            // list_len(2) name_type(1) name_len(2) name
            let name_type = *rec.get(data + 2)?;
            let name_len = u16::from_be_bytes([*rec.get(data + 3)?, *rec.get(data + 4)?]) as usize;
            let name_at = data + 5;
            if name_type != 0 || name_at + name_len > rec.len() || name_len == 0 {
                return None;
            }
            return Some((name_at, name_len));
        }
        p = data + len;
    }
    None
}

/// Alan adında ikinci seviye etiketin ortasının, alan adı içindeki konumu.
/// "gateway.discord.gg" -> "discord" etiketinin ortası.
pub fn midsld_offset(host: &[u8]) -> usize {
    let host = host.strip_suffix(b".").unwrap_or(host);
    let dots: Vec<usize> = host
        .iter()
        .enumerate()
        .filter(|(_, b)| **b == b'.')
        .map(|(i, _)| i)
        .collect();
    let (start, end) = match dots.len() {
        0 => (0, host.len()),
        1 => (0, dots[0]),
        n => (dots[n - 2] + 1, dots[n - 1]),
    };
    let len = end - start;
    start + (len / 2).max(1).min(len)
}

/// Tek TLS kaydını, payload içindeki `pos` noktasından iki kayda böler.
pub fn split_tls_record(rec: &[u8], pos: usize) -> Option<Vec<u8>> {
    let rec_len = tls_record_len(rec)?;
    if rec.len() != rec_len {
        return None;
    }
    let payload = &rec[5..];
    if pos == 0 || pos >= payload.len() {
        return None;
    }
    let (a, b) = payload.split_at(pos);
    let mut out = Vec::with_capacity(rec.len() + 5);
    for part in [a, b] {
        out.extend_from_slice(&[rec[0], rec[1], rec[2]]);
        out.extend_from_slice(&(part.len() as u16).to_be_bytes());
        out.extend_from_slice(part);
    }
    Some(out)
}

/// İstemcinin ilk TLS kaydını DPI'ın okuyamayacağı hale getirir.
/// Dönüş: (gönderilecek baytlar, SNI alan adı varsa).
pub fn desync_client_hello(rec: &[u8]) -> (Vec<u8>, Option<String>) {
    let Some((sni_at, sni_len)) = find_sni(rec) else {
        return (rec.to_vec(), None);
    };
    let host = &rec[sni_at..sni_at + sni_len];
    let host_str = String::from_utf8_lossy(host).into_owned();
    // kayıt içindeki konum -> payload içindeki konum
    let pos = sni_at + midsld_offset(host) - 5;
    match split_tls_record(rec, pos) {
        Some(out) => (out, Some(host_str)),
        None => (rec.to_vec(), Some(host_str)),
    }
}

/// Düz HTTP isteğinde `Host:` başlığını `hoSt:` yapar.
pub fn host_spell(buf: &mut [u8]) -> bool {
    const METHODS: [&[u8]; 8] = [
        b"GET ", b"POST ", b"HEAD ", b"PUT ", b"DELETE ", b"OPTIONS ", b"PATCH ", b"CONNECT ",
    ];
    if !METHODS.iter().any(|m| buf.starts_with(m)) {
        return false;
    }
    if let Some(i) = buf.windows(7).position(|w| w == b"\r\nHost:") {
        buf[i + 2..i + 6].copy_from_slice(b"hoSt");
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal ama geçerli bir ClientHello kaydı üretir.
    fn client_hello(host: &str) -> Vec<u8> {
        let mut sni = Vec::new();
        let name = host.as_bytes();
        sni.extend_from_slice(&((name.len() + 3) as u16).to_be_bytes());
        sni.push(0);
        sni.extend_from_slice(&(name.len() as u16).to_be_bytes());
        sni.extend_from_slice(name);

        let mut exts = Vec::new();
        // önce alakasız bir uzantı (supported_versions)
        exts.extend_from_slice(&[0x00, 0x2b, 0x00, 0x03, 0x02, 0x03, 0x04]);
        exts.extend_from_slice(&EXT_SERVER_NAME.to_be_bytes());
        exts.extend_from_slice(&(sni.len() as u16).to_be_bytes());
        exts.extend_from_slice(&sni);

        let mut body = vec![0x03, 0x03];
        body.extend_from_slice(&[7u8; 32]);
        body.push(32);
        body.extend_from_slice(&[9u8; 32]);
        body.extend_from_slice(&[0x00, 0x02, 0x13, 0x01]);
        body.extend_from_slice(&[0x01, 0x00]);
        body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
        body.extend_from_slice(&exts);

        let mut hs = vec![HS_CLIENT_HELLO];
        hs.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        hs.extend_from_slice(&body);

        let mut rec = vec![TLS_HANDSHAKE, 0x03, 0x01];
        rec.extend_from_slice(&(hs.len() as u16).to_be_bytes());
        rec.extend_from_slice(&hs);
        rec
    }

    #[test]
    fn finds_sni() {
        let rec = client_hello("gateway.discord.gg");
        let (at, len) = find_sni(&rec).unwrap();
        assert_eq!(&rec[at..at + len], b"gateway.discord.gg");
    }

    #[test]
    fn midsld_positions() {
        assert_eq!(midsld_offset(b"gateway.discord.gg"), 8 + 3); // "dis|cord"
        assert_eq!(midsld_offset(b"discord.com"), 3);
        assert_eq!(midsld_offset(b"localhost"), 4);
    }

    #[test]
    fn split_reassembles_to_same_payload() {
        let rec = client_hello("cdn.discordapp.com");
        let (out, host) = desync_client_hello(&rec);
        assert_eq!(host.as_deref(), Some("cdn.discordapp.com"));
        assert_eq!(out.len(), rec.len() + 5);
        // iki kayıt
        let l1 = tls_record_len(&out).unwrap();
        let l2 = tls_record_len(&out[l1..]).unwrap();
        assert_eq!(l1 + l2, out.len());
        // payload'lar birleşince orijinal payload
        let mut joined = out[5..l1].to_vec();
        joined.extend_from_slice(&out[l1 + 5..]);
        assert_eq!(joined, rec[5..]);
        // bölme noktası alan adının içinde: ilk kayıt "cdn.disco" ile bitiyor
        assert!(out[..l1].ends_with(b"cdn.disco"));
    }

    #[test]
    fn non_client_hello_untouched() {
        let rec = vec![0x17, 0x03, 0x03, 0x00, 0x02, 1, 2];
        assert_eq!(desync_client_hello(&rec).0, rec);
    }

    #[test]
    fn host_spelling() {
        let mut req = b"GET / HTTP/1.1\r\nHost: discord.com\r\n\r\n".to_vec();
        assert!(host_spell(&mut req));
        assert!(req.windows(5).any(|w| w == b"hoSt:"));
    }
}
