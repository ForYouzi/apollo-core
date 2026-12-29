use super::*;

#[tokio::test]
async fn fragmented_header_preserves_coalesced_frames() {
    let (mut a, b) = tokio::io::duplex(3);
    let send = async {
        a.write_all(b"{\"stream\":1}\n").await.unwrap();
        a.write_all(&wire::encode(1, wire::DATA, &[0, 255])).await.unwrap();
        a.write_all(&wire::encode(1, wire::CLOSE, &[])).await.unwrap();
    };
    let receive = async {
        let mut b = BufReader::new(b);
        assert_eq!(header(&mut b, SETUP).await.unwrap()["stream"], 1);
        assert_eq!(frame(&mut b, false).await.unwrap(), Frame::Data(1, vec![0, 255]));
        assert_eq!(frame(&mut b, false).await.unwrap(), Frame::Eof);
    };
    tokio::join!(send, receive);
}

#[tokio::test(start_paused = true)]
async fn headers_need_a_bounded_terminated_line() {
    let (_held, mut b) = tokio::io::duplex(1);
    assert!(header(&mut BufReader::new(&mut b), SETUP).await.is_err());
    assert!(header(&mut &b"{}"[..], SETUP).await.is_err());
    let line = format!("{}{{}}\n", " ".repeat(65534));
    assert!(header(&mut line.as_bytes(), SETUP).await.is_err());
}

#[tokio::test]
async fn bad_channels_lengths_and_transitions() {
    for (ch, tag, bytes) in [
        (2, wire::DATA, vec![1]),
        (1, wire::CREDIT, vec![]),
        (1, wire::CLOSE, vec![1]),
        (0, wire::CLOSE, vec![]),
        (1, wire::DATA, vec![0; MAX + 1]),
    ] {
        assert!(frame(&mut &wire::encode(ch, tag, &bytes)[..], false).await.is_err());
    }
    for tag in [wire::DATA, wire::CLOSE] {
        let data = [wire::encode(1, wire::CLOSE, &[]), wire::encode(1, tag, &[])].concat();
        assert!(input(&mut &data[..], tokio::io::sink()).await.is_err());
    }
}

#[tokio::test]
async fn loopback_prefers_v4_then_retries_only_when_unavailable() {
    use tokio::net::TcpListener;
    let v6 = TcpListener::bind("[::1]:0").await.unwrap();
    let port = v6.local_addr().unwrap().port();
    let v4 = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    assert!(bridge::connect(port).await.unwrap().peer_addr().unwrap().is_ipv4());
    // macOS takes a moment to close a listener: until then it may still accept, or reset.
    let soon = |done: fn(&Result<std::net::SocketAddr, String>) -> bool| async move {
        for _ in 0..200 {
            // One that was reset meanwhile has no peer any more.
            let peer = |s: tokio::net::TcpStream| s.peer_addr().map_err(|e| e.to_string());
            let result = bridge::connect(port).await.map_err(|e| e.message).and_then(peer);
            if done(&result) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the closed listener still answers");
    };
    drop(v4);
    soon(|r| r.as_ref().is_ok_and(|peer| peer.is_ipv6())).await;
    drop(v6);
    soon(|r| r.as_ref().is_err_and(|e| e.contains("127.0.0.1") && e.contains("::1"))).await;
}

#[tokio::test(start_paused = true)]
async fn setup_accepts_a_reply_after_the_incoming_header_deadline() {
    let (mut sender, reader) = tokio::io::duplex(16);
    let mut reader = BufReader::new(reader);
    let delayed = async {
        tokio::time::sleep(Duration::from_secs(6)).await;
        sender.write_all(b"{}\n").await.unwrap();
    };
    let (_, reply) = tokio::join!(delayed, header(&mut reader, SETUP));
    assert!(reply.is_ok());
}
