use base64::{engine::general_purpose::STANDARD, Engine as _};
use eukhe_tern::paste::{should_collapse_text, PasteController, PasteError, Transition};

fn packet(controller: &mut PasteController, body: &str) -> Transition {
    controller.feed(body.as_bytes())
}

fn listing(controller: &mut PasteController, pw: &str, data: &[u8]) -> Transition {
    packet(
        controller,
        &format!(
            "type=read:status=DATA:mime=Lg==:pw={pw};{}",
            STANDARD.encode(data)
        ),
    )
}

fn read_id(step: Transition, pw: &str, mime: &str) -> Result<String, &'static str> {
    let Transition::Read(raw) = step else {
        return Err("no read request for supported offer");
    };
    let suffix = format!(
        ":pw={pw}:name=UGFzdGUgZXZlbnQ=;{}\x1b\\",
        STANDARD.encode(mime)
    );
    let id = raw
        .strip_prefix("\x1b]5522;type=read:id=")
        .and_then(|tail| tail.strip_suffix(&suffix))
        .ok_or("invalid request framing, credentials or MIME choice")?;
    assert!(!id.is_empty() && id.len() <= 512);
    assert!(id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"_+.-".contains(&b)));
    Ok(id.to_owned())
}

fn offer(
    controller: &mut PasteController,
    pw: &str,
    types: &[u8],
    mime: &str,
) -> Result<String, &'static str> {
    packet(controller, &format!("type=read:status=OK:pw={pw}"));
    listing(controller, pw, types);
    read_id(
        packet(controller, &format!("type=read:status=DONE:pw={pw}")),
        pw,
        mime,
    )
}

fn reply(controller: &mut PasteController, id: &str, status: &str) -> Transition {
    packet(controller, &format!("type=read:status={status}:id={id}"))
}

fn chunk(controller: &mut PasteController, id: &str, mime: &str, bytes: &[u8]) -> Transition {
    packet(
        controller,
        &format!(
            "type=read:status=DATA:id={id}:mime={};{}",
            STANDARD.encode(mime),
            STANDARD.encode(bytes)
        ),
    )
}

#[test]
fn split_mime_offer_and_independently_padded_image_chunks() -> Result<(), &'static str> {
    let mut c = PasteController::new();
    c.feed(b"type=read:status=OK:pw=c2VjcmV0");
    assert!(c.is_reading());
    listing(&mut c, "c2VjcmV0", b"text/plain image/jpeg image/p");
    listing(&mut c, "c2VjcmV0", b"ng\n");
    let id = read_id(
        c.feed(b"type=read:status=DONE:pw=c2VjcmV0"),
        "c2VjcmV0",
        "image/png",
    )?;
    reply(&mut c, &id, "OK");
    let mut data = vec![0xab; 4096];
    chunk(&mut c, &id, "image/png", &data);
    chunk(&mut c, &id, "image/png", b"tail");
    data.extend_from_slice(b"tail");
    assert_eq!(
        reply(&mut c, &id, "DONE"),
        Transition::Done {
            mime: "image/png".into(),
            bytes: data
        }
    );
    assert!(!c.is_reading());
    Ok(())
}

#[test]
fn overlapping_replies_are_delivered_in_offer_order() -> Result<(), &'static str> {
    let mut c = PasteController::new();
    let first = offer(&mut c, "YQ==", b"text/html text/plain\n", "text/plain")?;
    reply(&mut c, &first, "OK");
    chunk(&mut c, &first, "text/plain", b"a");
    let second = offer(
        &mut c,
        "Yg==",
        b"text/plain text/uri-list\n",
        "text/uri-list",
    )?;
    reply(&mut c, &second, "OK");
    chunk(&mut c, &second, "text/uri-list", b"file:///x.png");
    assert_eq!(reply(&mut c, &second, "DONE"), Transition::Ignored);
    assert_eq!(c.next_ready(), None);
    chunk(&mut c, &first, "text/plain", b"b");
    assert_eq!(
        reply(&mut c, &first, "DONE"),
        Transition::Done {
            mime: "text/plain".into(),
            bytes: b"ab".to_vec()
        }
    );
    assert!(c.is_reading());
    assert_eq!(
        c.next_ready(),
        Some(Transition::Done {
            mime: "text/uri-list".into(),
            bytes: b"file:///x.png".to_vec()
        })
    );
    assert!(!c.is_reading());
    Ok(())
}

#[test]
fn late_replies_after_refusal_cannot_pollute_the_next_paste() -> Result<(), &'static str> {
    let mut c = PasteController::new();
    let expired = offer(&mut c, "YQ==", b"image/png\n", "image/png")?;
    assert_eq!(
        reply(&mut c, &expired, "EPERM"),
        Transition::Failed(PasteError::Refused)
    );
    let current = offer(&mut c, "Yg==", b"image/png\n", "image/png")?;
    reply(&mut c, &current, "OK");
    assert_eq!(
        chunk(&mut c, &expired, "image/png", b"old"),
        Transition::Ignored
    );
    assert_eq!(reply(&mut c, &expired, "EPERM"), Transition::Ignored);
    assert_eq!(
        reply(&mut c, &current, "DONE"),
        Transition::Failed(PasteError::Empty)
    );
    assert!(!c.is_reading());
    Ok(())
}

#[test]
fn failure_of_first_read_releases_completed_second_read() -> Result<(), &'static str> {
    let mut c = PasteController::new();
    c.feed(b"type=read:status=OK:pw=YQ==");
    let second = offer(&mut c, "Yg==", b"text/plain\n", "text/plain")?;
    reply(&mut c, &second, "OK");
    chunk(&mut c, &second, "text/plain", b"second");
    reply(&mut c, &second, "DONE");
    for malformed in ["type=read:status=OK:status=OK", "type=read:status=DONE"] {
        assert_eq!(
            packet(&mut c, malformed),
            Transition::Failed(PasteError::Malformed)
        );
        assert_eq!(c.next_ready(), None);
    }
    listing(&mut c, "YQ==", b"text/plain\n");
    let first = read_id(
        c.feed(b"type=read:status=DONE:pw=YQ=="),
        "YQ==",
        "text/plain",
    )?;
    assert_eq!(
        reply(&mut c, &first, "EPERM"),
        Transition::Failed(PasteError::Refused)
    );
    assert_eq!(
        c.next_ready(),
        Some(Transition::Done {
            mime: "text/plain".into(),
            bytes: b"second".to_vec()
        })
    );
    Ok(())
}

#[test]
fn damaged_chunks_never_complete_with_partial_bytes() -> Result<(), &'static str> {
    for (mime, data, error) in [
        ("aW1hZ2UvcG5n", "!!!!", PasteError::Base64),
        ("dGV4dC9wbGFpbg==", "Yg==", PasteError::Malformed),
    ] {
        let mut c = PasteController::new();
        let id = offer(&mut c, "YQ==", b"image/png\n", "image/png")?;
        reply(&mut c, &id, "OK");
        chunk(&mut c, &id, "image/png", b"first");
        let broken = format!("type=read:status=DATA:id={id}:mime={mime};{data}");
        assert_eq!(packet(&mut c, &broken), Transition::Failed(error));
        assert_eq!(reply(&mut c, &id, "DONE"), Transition::Ignored);
        assert!(!c.is_reading());
    }
    Ok(())
}

#[test]
fn invalid_credentials_and_out_of_sequence_data_are_rejected() -> Result<(), &'static str> {
    let mut c = PasteController::new();
    assert!(matches!(
        c.feed(b"type=read:status=OK:pw=YQ==\x1b\\"),
        Transition::Failed(_)
    ));
    assert!(matches!(
        c.feed(b"type=read:status=OK:pw=YQ==:pw=Yg=="),
        Transition::Failed(_)
    ));
    assert!(!c.is_reading());
    let id = offer(&mut c, "YQ==", b"text/plain\n", "text/plain")?;
    assert_eq!(
        chunk(&mut c, &id, "text/plain", b"no OK"),
        Transition::Failed(PasteError::Malformed)
    );
    assert!(!c.is_reading());
    Ok(())
}

#[test]
fn oversized_frame_releases_read_even_when_encoded_length_fits() -> Result<(), &'static str> {
    let mut c = PasteController::new();
    let id = offer(&mut c, "YQ==", b"image/png\n", "image/png")?;
    reply(&mut c, &id, "OK");
    assert_eq!(
        chunk(&mut c, &id, "image/png", &[0; 4097]),
        Transition::Failed(PasteError::TooLarge)
    );
    assert!(!c.is_reading());
    Ok(())
}

#[test]
fn collapse_counts_scalar_values_and_includes_trailing_empty_lines() {
    assert!(!should_collapse_text(&"ä".repeat(1000)));
    assert!(should_collapse_text(&"ä".repeat(1001)));
    assert!(!should_collapse_text(&"x\n".repeat(9)));
    assert!(should_collapse_text(&"x\n".repeat(10)));
}

#[test]
fn primary_selection_requires_a_primary_read() -> Result<(), &'static str> {
    let mut c = PasteController::new();
    c.feed(b"type=read:status=OK:loc=primary:pw=YQ==");
    listing(&mut c, "YQ==", b"text/plain\n");
    let Transition::Read(raw) = c.feed(b"type=read:status=DONE:pw=YQ==") else {
        return Err("missing primary request");
    };
    let (header, _) = raw
        .split_once(":loc=primary:pw=YQ==:name=")
        .ok_or("selection lost")?;
    let id = header
        .strip_prefix("\x1b]5522;type=read:id=")
        .ok_or("missing id")?;
    packet(&mut c, &format!("type=read:status=OK:loc=primary:id={id}"));
    chunk(&mut c, id, "text/plain", b"x");
    assert_eq!(
        reply(&mut c, id, "DONE"),
        Transition::Done {
            mime: "text/plain".into(),
            bytes: b"x".to_vec()
        }
    );
    Ok(())
}

#[test]
fn foreign_offer_packets_cannot_change_the_selected_type() {
    let mut c = PasteController::new();
    c.feed(b"type=read:status=OK:pw=YQ==");
    listing(&mut c, "YQ==", b"application/pdf\n");
    listing(&mut c, "Yg==", b"image/png\n");
    c.feed(b"type=read:status=DONE:pw=Yg==");
    assert_eq!(
        c.feed(b"type=read:status=DONE:pw=YQ=="),
        Transition::Failed(PasteError::Unsupported)
    );
    assert!(!c.is_reading());
}
