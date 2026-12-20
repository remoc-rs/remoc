# Peer-to-peer whiteboard

A shared whiteboard that is served by the web browser that has started it. Others join
by opening a link or scanning a QR code. The browsers are connected by
[iroh](https://docs.rs/iroh), so there is no application server.

The whiteboard is closed after one hour, see `MAX_DURATION` in `src/lib.rs`.

You can [try it online](https://remoc.rs/examples/whiteboard.html).

* `src/lib.rs` contains the remote traits and the implementation of the whiteboard.
* `src/web.rs` connects the browsers and exports the whiteboard to JavaScript.
* `www` contains the web page.

## Running

Install the WebAssembly target and `wasm-pack`:

```console
rustup target add wasm32-unknown-unknown
cargo install wasm-pack
```

Then build the web page and serve it using any web server for static files:

```console
./examples/whiteboard/build.sh
python3 -m http.server 9873 --directory examples/whiteboard/target/web
```

Open <http://127.0.0.1:9873> and start a whiteboard. To join it from another device,
open the page using the IP address of your computer and make the web server reachable
from your network.

Browsers always connect through a relay server. By default the public relay servers of
iroh are used. Append `?relay=<URL>` to the address of the page to use another one.

The test shares a whiteboard over an in-memory connection and does not need a browser:

```console
cargo test --manifest-path examples/whiteboard/Cargo.toml
```
