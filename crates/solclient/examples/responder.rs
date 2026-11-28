//! Test responder: consumes a queue and answers every message that carries a
//! reply-to destination, copying its correlation id. Used to verify the
//! client's "Listen reply" path against a real broker.
//!
//! ```text
//! cargo run -p solclient --example responder -- <libsolclient> <host> <vpn> <user> <password> <queue> [count]
//! ```

use std::sync::mpsc;

use solclient::{Context, FlowOptions, OutMessage, Session, SessionOptions, SolClient};

struct Request {
    msg_id: Option<u64>,
    reply_to: Option<(solclient::DestinationKind, String)>,
    correlation_id: Option<String>,
    payload: String,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 6 {
        eprintln!("usage: responder <lib> <host> <vpn> <user> <password> <queue> [count]");
        std::process::exit(2);
    }
    let count: usize = args.get(6).and_then(|c| c.parse().ok()).unwrap_or(usize::MAX);

    let lib = SolClient::load(Some(std::path::Path::new(&args[0])))?;
    let ctx = Context::new(&lib)?;
    let opts = SessionOptions {
        host: args[1].clone(),
        vpn: args[2].clone(),
        user: args[3].clone(),
        password: args[4].clone(),
        ..Default::default()
    };
    let session = Session::create(&ctx, &opts, |ev| eprintln!("session event: {ev:?}"))?;
    session.connect()?;

    let (tx, rx) = mpsc::channel::<Request>();
    // Sending from inside a flow callback can block the context thread, so
    // the callback only forwards; replies are sent from this thread.
    let flow = session.create_flow(
        &FlowOptions::consume(&args[5]),
        move |m| {
            let _ = tx.send(Request {
                msg_id: m.msg_id(),
                reply_to: m.reply_to(),
                correlation_id: m.correlation_id(),
                payload: m.payload().into_text(),
            });
        },
        |ev| eprintln!("flow event: {ev:?}"),
    )?;
    eprintln!("responder listening on {}", args[5]);

    for (n, req) in rx.iter().enumerate() {
        if let Some((kind, dest)) = &req.reply_to {
            let mut reply = OutMessage::new(&lib)?;
            reply.set_destination(*kind, dest)?;
            reply.set_persistent(true)?;
            if let Some(c) = &req.correlation_id {
                reply.set_correlation_id(c)?;
            }
            reply.set_stream_bytes(format!("{{\"reply\":\"OK\",\"echo\":{:?}}}", req.payload).as_bytes())?;
            session.send(&reply)?;
            eprintln!("replied to {dest} correlation={:?}", req.correlation_id);
        } else {
            eprintln!("no reply-to; consumed only");
        }
        if let Some(id) = req.msg_id {
            flow.ack(id)?;
        }
        if n + 1 >= count {
            break;
        }
    }
    Ok(())
}
