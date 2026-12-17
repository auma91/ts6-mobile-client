//! Foreground, private, loopback-only host for the shared session owner.
//! A big-endian u16 frames the existing private record, followed by S for
//! each snapshot and C to close. No credentials or addresses on argv.
use super::*;
use crate::state::native::{Request as Call, serve};
use std::io::Write;
use tokio::sync::mpsc;

const HEADER: &str = "native-session-v1";

fn start(input: &mut impl Read) -> Option<Request> {
    let mut length = [0; 2];
    input.read_exact(&mut length).ok()?;
    let size = usize::from(u16::from_be_bytes(length));
    if size == 0 || size > 2304 + Profile::LoopbackOnly.prefix().len() {
        return None;
    }
    let mut record = Zeroizing::new(vec![0; size]);
    input.read_exact(&mut record).ok()?;
    let request = parse_record(&record[..], HEADER, Profile::LoopbackOnly)?;
    let mut first = [0];
    input.read_exact(&mut first).ok()?;
    (first[0] == b'S').then_some(request)
}

fn calls(input: &mut impl Read, sender: mpsc::Sender<Call>, output: &mut impl Write) -> Run {
    for _ in 0..32 {
        let (reply, result) = oneshot::channel();
        sender
            .blocking_send(Call::Snapshot(reply))
            .map_err(|_| "native_gone")?;
        let view = result.blocking_recv().map_err(|_| "native_gone")??;
        writeln!(
            output,
            "snapshot=true rooms={} members={} placed=true muted=true",
            view.rooms, view.members
        )
        .and_then(|_| output.flush())
        .map_err(|_| "native_output")?;
        let mut next = [0];
        input.read_exact(&mut next).map_err(|_| "native_eof")?;
        match next[0] {
            b'S' => continue,
            b'C' => {
                let (reply, result) = oneshot::channel();
                sender
                    .blocking_send(Call::Close(reply))
                    .map_err(|_| "native_gone")?;
                return result.blocking_recv().map_err(|_| "native_gone")?;
            }
            _ => return Err("native_input"),
        }
    }
    Err("native_limit")
}

pub(crate) async fn run() -> Run {
    let (send, receive) = oneshot::channel();
    let (sender, requests) = mpsc::channel(1);
    let (finished, done) = oneshot::channel();
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        if let Some(request) = start(&mut input)
            && send.send(request).is_ok()
        {
            let _ = finished.send(calls(&mut input, sender, &mut io::stdout()));
        }
    });
    let request = timeout(Duration::from_secs(3), receive)
        .await
        .map_err(|_| "native_input")?
        .map_err(|_| "native_input")?;
    let Request {
        destination,
        password,
    } = request;
    let mut side = disposable(destination.target, password).ok_or("native_identity")?;
    let deadline = Deadline::now() + Duration::from_secs(45);
    let result = async {
        let admitted = timeout_at(deadline, connect(&mut side, &destination, true))
            .await
            .map_err(|_| "deadline")??;
        if !alone(&admitted.placement, destination.room, true) {
            return Err("lab_audience");
        }
        serve(&admitted.placement, admitted.handle, requests, deadline).await?;
        timeout_at(deadline, done)
            .await
            .map_err(|_| "deadline")?
            .map_err(|_| "native_gone")?
    }
    .await;
    let closed = close(&mut side.0).await;
    drop(side);
    println!("local_closed={closed}");
    result?;
    closed.then_some(()).ok_or("native_close")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framed_open_is_isolated_and_requires_a_first_read() {
        let flag = OsString::from("--sdk-native-session");
        assert!(invocation(std::slice::from_ref(&flag)).is_none());
        assert!(matches!(
            invocation(&[OsString::from("--sdk-loopback-only"), flag]),
            Some(Invocation::Native)
        ));
        for (record, ok) in [
            (
                "loopback-only-v1\nnative-session-v1\nexample\n1\n9987\nexample",
                true,
            ),
            (
                "loopback-only-v1\nnative-session-v1\nexample\n1\n192.0.2.1:9987\nexample",
                false,
            ),
            (
                "loopback-only-v1\nrestricted-lab-v1\nexample\n1\n9987\nexample",
                false,
            ),
        ] {
            let mut bytes = (record.len() as u16).to_be_bytes().to_vec();
            bytes.extend(record.as_bytes());
            assert!(start(&mut bytes.as_slice()).is_none());
            bytes.extend(b"SSC");
            let mut input = bytes.as_slice();
            assert_eq!(start(&mut input).is_some(), ok);
            if ok {
                assert_eq!(input, b"SC");
            }
        }
    }
}
