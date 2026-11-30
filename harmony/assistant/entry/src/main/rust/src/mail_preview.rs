use mail_parser::{
    Address, Encoding, MessageParser, MimeHeaders, PartType,
    decoders::{base64::base64_decode, quoted_printable::quoted_printable_decode},
};
use serde::Serialize;

#[derive(Serialize)]
pub struct MailPreview {
    subject: String,
    from: String,
    to: String,
    cc: String,
    date: String,
    body: String,
    html: String,
    attachments: Vec<MailAttachment>,
}

#[derive(Serialize)]
struct MailAttachment {
    index: usize,
    name: String,
}

fn addresses(addresses: Option<&Address<'_>>) -> String {
    addresses
        .into_iter()
        .flat_map(Address::iter)
        .map(
            |contact| match (contact.name.as_deref(), contact.address.as_deref()) {
                (Some(name), Some(address)) => format!("{name} <{address}>"),
                (Some(name), None) => name.to_owned(),
                (None, address) => address.unwrap_or_default().to_owned(),
            },
        )
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn preview(bytes: &[u8]) -> Option<MailPreview> {
    let message = MessageParser::default().parse(bytes)?;
    let html = if message
        .html_part(0)
        .is_some_and(|part| matches!(part.body, PartType::Html(_)))
    {
        // 清理邮件中的可执行内容和远程资源，原始 MIME 数据仍用于保存。
        ammonia::Builder::default()
            .rm_tags(["img"])
            .clean(&message.body_html(0).unwrap_or_default())
            .to_string()
    } else {
        String::new()
    };
    let attachments = message
        .attachments()
        .enumerate()
        .map(|(index, part)| MailAttachment {
            index,
            name: part.attachment_name().map_or_else(
                || format!("附件 {}", index + 1),
                |name| {
                    name.chars()
                        .map(|c| {
                            if c.is_control() || c == '/' || c == '\\' {
                                '_'
                            } else {
                                c
                            }
                        })
                        .collect()
                },
            ),
        })
        .collect();
    Some(MailPreview {
        subject: message
            .subject()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or("无主题")
            .to_owned(),
        from: addresses(message.from()),
        to: addresses(message.to()),
        cc: addresses(message.cc()),
        date: message
            .date()
            .map(|date| date.to_rfc3339())
            .unwrap_or_default(),
        body: if html.is_empty() {
            message.body_text(0).unwrap_or_default().into_owned()
        } else {
            String::new()
        },
        html,
        attachments,
    })
}

pub fn attachment(bytes: &[u8], index: u32) -> Option<Vec<u8>> {
    let message = MessageParser::default().parse(bytes)?;
    let part = message.attachment(index)?;
    let raw = bytes.get(part.raw_body_offset() as usize..part.raw_end_offset() as usize)?;
    match part.encoding {
        Encoding::None => Some(raw.to_vec()),
        Encoding::Base64 => base64_decode(raw),
        Encoding::QuotedPrintable => quoted_printable_decode(raw),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_mime_and_preserves_attachment_octets() {
        let source = b"Subject: =?UTF-8?B?6YKu5Lu2?=\r\nFrom: Alice <alice@example.com>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/html\r\n\r\n<b>HTML</b><script>bad</script><img src=https://example.com/pixel>\r\n--x\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=example.bin\r\nContent-Transfer-Encoding: base64\r\n\r\nAAH+/w==\r\n--x--\r\n";
        let view = preview(source).unwrap();
        assert_eq!(view.subject, "邮件");
        assert_eq!(view.from, "Alice <alice@example.com>");
        assert_eq!(view.html, "<b>HTML</b>");
        assert_eq!(view.attachments[0].name, "example.bin");
        assert_eq!(attachment(source, 0).unwrap(), [0, 1, 254, 255]);
    }
}
