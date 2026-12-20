//! Remote trait calls, channels and callbacks between two machines connected by iroh.
//!
//! Two libraries share the work in this example:
//!
//! * **iroh** establishes the connection. Every program has an endpoint that is identified
//!   by a public key. You connect to this key instead of an IP address, and iroh finds a
//!   way to the other machine, even if both are behind NAT. The result is an encrypted
//!   connection that transports streams of bytes.
//! * **Remoc** turns such a stream of bytes into something you can program against. You
//!   write a Rust trait, and the other machine calls its methods. Arguments and return
//!   values can contain channels and clients for further objects, which keep working after
//!   the call has returned.
//!
//! There is no message enum, no serialization code and no interface definition language.
//!
//! Run the program without arguments on the machine that should be controlled. Then run it
//! on another machine with the endpoint id that has been printed.

use iroh::{Endpoint, EndpointId, endpoint::presets};
use remoc::{codec, prelude::*};
use std::{error::Error, sync::Arc, sync::Mutex, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader, stdin},
    time::{Instant, sleep},
};

/// Identifies the protocol of this example to iroh.
///
/// An endpoint can serve multiple protocols. Both sides must specify the same identifier,
/// otherwise the connection is refused. Change it if you make incompatible changes.
const ALPN: &[u8] = b"remoc-example/machine/1";

/// Provided by the machine that should be reachable from everywhere.
///
/// This trait is the whole protocol. The attribute generates `MachineClient`, which
/// implements the trait by forwarding each call to the other side, and servers such as
/// `MachineServerShared`, which execute these calls on your object.
///
/// A call over the network can always fail, for example because the connection was lost.
/// Thus, every method returns a `Result` with an error that can represent this.
#[rtc::remote]
pub trait Machine {
    /// Returns the operating system of the machine.
    async fn os(&self) -> Result<String, rtc::CallError>;

    /// Returns a channel that receives the uptime every second.
    ///
    /// The receiver is an ordinary return value. Remoc connects it to the sender, which
    /// stays on the machine, and the values are sent over the existing connection.
    async fn uptime(&self) -> Result<rch::mpsc::Receiver<Duration>, rtc::CallError>;

    /// Restarts the machine, if the operator agrees.
    ///
    /// The argument is a client for an object that lives at the operator. The machine can
    /// use it to call back, without the operator having to accept a connection.
    async fn restart(&self, operator: OperatorClient) -> Result<bool, rtc::CallError>;
}

/// Provided by the person controlling the machine, so that the machine can call back.
///
/// In Remoc there is no fixed client or server role. Both sides can provide objects.
#[rtc::remote]
pub trait Operator {
    /// Asks the operator a question.
    async fn confirm(&self, question: String) -> Result<bool, rtc::CallError>;
}

/// The object that is called by the operators.
struct MachineObj {
    started: Mutex<Instant>,
}

// This is an ordinary implementation of the trait. Nothing in here needs to know that the
// calls arrive over a network.
impl Machine for MachineObj {
    async fn os(&self) -> Result<String, rtc::CallError> {
        Ok(std::env::consts::OS.to_string())
    }

    async fn uptime(&self) -> Result<rch::mpsc::Receiver<Duration>, rtc::CallError> {
        // A remote channel is used like an mpsc channel from Tokio. However, its halves can be
        // sent to another machine.
        let (tx, rx) = rch::mpsc::channel();
        let started = *self.started.lock().unwrap();

        tokio::spawn(async move {
            // Sending fails once the operator drops the receiver or disconnects, so this
            // task ends by itself. If the operator receives too slowly, sending waits.
            while tx.send(started.elapsed()).await.is_ok() {
                sleep(Duration::from_secs(1)).await;
            }
        });

        // The method returns at once, while the task above continues to send.
        Ok(rx)
    }

    async fn restart(&self, operator: OperatorClient) -> Result<bool, rtc::CallError> {
        // This calls from the machine to the operator over the same connection and waits
        // for the answer. Other calls are still processed in the meantime.
        let confirmed = operator.confirm("Really restart?".to_string()).await?;

        if confirmed {
            println!("Pretending to restart");
            *self.started.lock().unwrap() = Instant::now();
        }

        Ok(confirmed)
    }
}

/// The object that is called by the machine.
struct OperatorObj;

impl Operator for OperatorObj {
    async fn confirm(&self, question: String) -> Result<bool, rtc::CallError> {
        println!("The machine asks: {question} [y/n]");
        let answer = BufReader::new(stdin()).lines().next_line().await;
        Ok(matches!(answer, Ok(Some(answer)) if answer.trim() == "y"))
    }
}

/// Makes this machine available to everyone who knows its endpoint id.
async fn serve() -> Result<(), Box<dyn Error>> {
    // --- iroh: become reachable ---

    // The preset uses the servers operated by the developers of iroh. They help finding the
    // other endpoint and relay the encrypted data if no direct connection is possible.
    //
    // This generates a new key, and thus a new endpoint id, on every start.
    // Store the key and set it using `Builder::secret_key` to keep the endpoint id.
    let endpoint =
        Endpoint::builder(presets::N0).alpns(vec![ALPN.to_vec()]).bind().await?;

    // Wait until the endpoint can be reached from other networks.
    endpoint.online().await;
    println!("To control this machine run: cargo run -- {}", endpoint.id());

    // The same object is shared by all operators.
    let machine = Arc::new(MachineObj { started: Mutex::new(Instant::now()) });

    while let Some(incoming) = endpoint.accept().await {
        let machine = machine.clone();
        tokio::spawn(async move {
            let Ok(connection) = incoming.await else { return };

            // iroh has verified that the operator owns the secret key belonging to this id.
            // Compare it with a list of known operators here to restrict access.
            println!("Connected to operator {}", connection.remote_id());

            // Accept the stream opened by the operator. One stream is sufficient, since
            // Remoc transfers all calls and channels over it.
            let Ok((iroh_tx, iroh_rx)) = connection.accept_bi().await else { return };

            // --- Remoc: provide our object ---

            // The server executes the calls that are made using the client.
            // Current limitations of the Rust compiler require that we explicitly
            // specify the codec.
            let (server, client) = MachineServerShared::<_, codec::Default>::new(machine);

            // Run Remoc over the stream and send the client to the operator.
            // This would look the same for a TCP connection or a Unix socket.
            let connect = remoc::Connect::io(remoc::Cfg::default(), iroh_rx, iroh_tx);
            if connect.provide(client).await.is_ok() {
                // Process calls until the operator disconnects.
                let _ = server.serve().await;
            }

            println!("Operator disconnected");
        });
    }

    Ok(())
}

/// Controls the machine with the specified endpoint id.
async fn control(machine_id: EndpointId) -> Result<(), Box<dyn Error>> {
    // --- iroh: connect to the machine ---

    // Keep the endpoint, since dropping it aborts the connection.
    let endpoint = Endpoint::bind(presets::N0).await?;

    // The endpoint id is all we need to know. iroh looks up how to reach the machine and
    // verifies that we are really talking to the owner of this key.
    let connection = endpoint.connect(machine_id, ALPN).await?;
    let (iroh_tx, iroh_rx) = connection.open_bi().await?;

    // --- Remoc: use the object of the machine ---

    // Run Remoc over the stream and receive the client sent by the machine.
    let machine: MachineClient =
        remoc::Connect::io(remoc::Cfg::default(), iroh_rx, iroh_tx).consume().await?;

    // A remote call. It looks like calling a method on a local object.
    println!("The machine is running {}", machine.os().await?);

    // A call that returns a channel. The machine sends a new value every second, and we
    // just receive them. There is no need to ask for each one.
    let mut uptime = machine.uptime().await?;
    for _ in 0..3 {
        if let Some(uptime) = uptime.recv().await? {
            println!("It has been up for {} s", uptime.as_secs());
        }
    }

    // Receiving further values is not necessary. Dropping the channel tells the machine
    // to stop sending, while the connection and all other channels remain usable.
    drop(uptime);

    // A call that lets the machine call us back. For that we serve an object of our own and
    // pass its client as an argument.
    let (server, operator) = OperatorServerShared::new(Arc::new(OperatorObj));
    tokio::spawn(server.serve());
    println!("Restarted: {}", machine.restart(operator).await?);

    endpoint.close().await;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    // Both roles are part of the same program, so they always use the same traits.
    // If they were separate programs, the traits would be placed into a shared crate.
    match std::env::args().nth(1) {
        Some(machine_id) => control(machine_id.parse()?).await,
        None => serve().await,
    }
}
