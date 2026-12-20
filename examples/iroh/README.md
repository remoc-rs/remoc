# RPC over iroh

In this example an operator controls a machine over a peer-to-peer connection
established by [iroh](https://docs.rs/iroh). The machine is identified by its public
key and can be behind NAT.

The operator calls the machine, receives its uptime over a channel and provides an
object that the machine calls for confirming a restart. The restart is only simulated.

Start the machine from the top-level repository directory:

    cargo run --manifest-path examples/iroh/Cargo.toml

It prints its endpoint id. Then start the operator on any other computer, or in
another terminal:

    cargo run --manifest-path examples/iroh/Cargo.toml -- <endpoint id>

The example uses the address lookup and public relay servers provided by the
developers of iroh.

See the guide to [RPC and channels over iroh](https://remoc.rs/iroh.html) for an
explanation.
