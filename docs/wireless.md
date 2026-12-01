# Wireless and networks

A radio in Litz belongs to the circuit, not to the chip adapter. A Wi-Fi router part, a Bluetooth beacon or a pair of packet radios put an air interface on the board, and any backend with the matching radio joins it. The network behind the air is answered by the simulator at simulated times, so a firmware that fetches a page or publishes a message produces the same bytes on every host and in CI.

## An access point

A `litz-wifi-router` part is the access point. Its attributes become the network:

```json
{
  "type": "litz-wifi-router",
  "id": "ap1",
  "attrs": { "ssid": "litz", "http": "hello from litz\n" }
}
```

The part has `3V3` and `GND` pins, which the diagram wires like any other part.

| Attribute | Meaning |
|---|---|
| `ssid` | Network name, default `litz`. |
| `psk` | Passphrase. Empty means an open network. |
| `channel` | 1 to 14, default 6. |
| `http` | Body served on port 80, default `hello from litz\n`. |
| `echo` | TCP echo port, default 7. `udp_echo` does the same over UDP. |
| `https` | Body on port 443. Empty leaves the port closed. |
| `ws`, `wss` | WebSocket and WebSocket-over-TLS echo ports. |
| `mqtt` | MQTT broker port, default 1883. `0` turns it off. |
| `nearby` | Networks a scan reports without joining, as `ssid=NAME[,rssi=-70]`. |

A project can replace the part's network for one project or one run. `[sim] wifi = "ssid=NAME,psk=PASS"` is the short form; `[sim.wifi]` takes the full set: `ssid`, `psk`, `channel`, `bssid`, `epoch` (the network's clock, for SNTP answers), `ap` entries for more joinable access points, `nearby`, `names` for fixed DNS answers, `resolve_unknown` (on by default, so any name resolves to the router), and `services = false` to turn the default HTTP and echo ports off. `[[sim.wifi.service]]` declares a port directly:

```toml
[[sim.wifi.service]]
port = 9000
reply = "READY\n"
wait = false

[[sim.wifi.service]]
port = 8883
mqtt = true
tls = true
```

A service is TCP unless `udp = true`. `reply` answers each connection with fixed text, `echo` sends bytes back, `websocket = true` answers the RFC 6455 upgrade, `mqtt = true` runs the broker, and `tls = true` puts the port behind TLS 1.3. `wait` (on by default) holds the reply until the guest sends its first byte, which is what an HTTP client expects and what a banner does not.

`--wifi SPEC` overrides the project for one run, with `ssid=`, `psk=`, `channel=` and `bssid=`. A radio only exists on the ESP32 family, so an `atmega328p` board refuses the option instead of ignoring it.

## Joining and using it

The guest code is ordinary firmware. `examples/micropython-wifi` joins the simulated access point from MicroPython, gets a lease, resolves a name and fetches a page:

```python
wlan = network.WLAN(network.STA_IF)
wlan.active(True)
wlan.connect("litz")
# ... wait for isconnected ...
address = socket.getaddrinfo("example.com", 80)[0][-1]
conn = socket.socket()
conn.connect(address)
conn.send(b"GET / HTTP/1.0\r\nHost: example.com\r\n\r\n")
```

No host network is involved, so the transcript is identical on a laptop and in CI:

```sh
litz test examples/micropython-wifi
```

What the router answers:

| Service | Behaviour |
|---|---|
| DNS | Every name resolves to the router unless `resolve_unknown = false`, which leaves only `names` entries. `.local` goes to mDNS. |
| HTTP | `http` body on port 80, `https` body on 443. |
| TCP and UDP echo | Port 7 and the `udp_echo` port send back what they receive. |
| TLS | TLS 1.3 with the simulated CA in `crates/litz-net/certs` (`api.litz.dev`, valid 2000 to 2100). |
| WebSocket | `ws` and `wss` ports echo text and binary frames. |
| MQTT | Broker on `mqtt`, speaking 3.1.1 and 5.0: clean and persistent sessions, shared subscriptions, QoS 0, 1 and 2, retained and will messages. |

The TLS handshake takes its randomness from a ChaCha20 generator seeded at compile time, so two runs of the same firmware produce identical records, and the same bytes appear in a native run and a wasm host. A guest trusts the server by loading `ca.pem`.

## The guest as an access point

The model also runs the guest in AP mode. There the chip is the access point and a virtual station takes the client's side: it follows the guest's beacons, completes open-system authentication and association, answers the WPA2-PSK four-way handshake as the supplicant, and takes a lease from the DHCP server the guest's own firmware runs. Nothing in that path is `litz-net`; the firmware under test supplies the beacons, management replies and DHCP answers.

Configure it with `[sim] wifi_sta`, or `--wifi-sta SPEC` for one run:

```toml
[sim]
wifi_sta = "ssid=litz-ap,psk=litz-pass"
```

`ssid` is the network the guest advertises. `psk` is the passphrase the virtual station offers; absent means an open network. `mac` sets the station's address, default `02:53:54:41:00:01`. `examples/micropython-softap` starts `network.WLAN(network.AP_IF)` on a classic ESP32 and prints the station and its address once it joins:

```python
ap = network.WLAN(network.AP_IF)
ap.active(True)
ap.config(essid="litz-ap", password="litz-pass", authmode=network.AUTH_WPA2_PSK)
print(ap.status("stations"))
```

`LITZ_ROM_DIR=build/micropython litz test examples/micropython-softap` runs it, after `tools/fetch-micropython.sh`. The same model works on the ESP32-C3, S3 and C6, all exercised by `crates/litz-cli/tests/softap.rs` with the official MicroPython images. The ESP32-P4 has no Wi-Fi radio. The ESP32-S31 has the Wi-Fi MAC model but no AP-mode firmware in the tree, so its AP path is not covered end to end.

The guest is either a station or an access point in one run: `wifi_sta` beside `wifi` (or a `litz-wifi-router` part) is refused, because AP+STA is not modelled. One virtual station is attached at a time. Probe requests are not sent, so a hidden SSID is not found; leases are not renewed; and keep-alive frames are not sent, so a guest that idles its stations out will disassociate the virtual one, which then rejoins. `--pcap-eth` records the Ethernet frames the guest carries; `--pcap` needs the virtual network and is refused here. `--pcap-air` works and records the beacons, authentication and association exchanges.

## Capturing the traffic

`--pcap FILE` writes every exchange the router answered as a nanosecond pcap: synthetic Ethernet II frames carrying IPv4, TCP, UDP and DNS, timestamped from simulated time. TLS records appear as ciphertext. The capture belongs to the network, not the backend, so an ESP32, a C6 and a wasm MCU produce the same bytes for the same firmware, and two runs produce byte-identical files.

`--pcap-air FILE` records every 802.11 frame the radio carries, and `--pcap-eth FILE` records the station's Ethernet frames. Both need a backend with a real radio behind them.

`--net` and `--hostfwd` are the one deliberate exit from the model: they put host sockets behind the gateway so a firmware can reach a real service. That path is not deterministic, so it is for interactive work and not for a test.

## Bluetooth

`litz-ble-beacon` is an advertiser:

```json
{
  "type": "litz-ble-beacon",
  "id": "beacon1",
  "attrs": { "name": "litz", "gatt": "180f.2a19=64" }
}
```

| Attribute | Meaning |
|---|---|
| `name` | Advertised name, 1 to 26 bytes. |
| `address` | Static address as `aa:bb:cc:dd:ee:ff`. Empty derives a stable address from the advertising data. |
| `rssi` | Reported signal strength, default −60. |
| `services` | Four-digit service UUIDs. |
| `adv`, `rsp` | Raw advertising and scan-response bytes in hex. `adv` and `name` are exclusive. |
| `gatt` | Services and characteristics a central can discover, as `180f.2a19=64, 180f.2a1a+w`. Flags after `+` are `r`, `w` and `n`. |

A beacon is reachable only through the chip's HCI controller, which the runner starts by patching the guest's own controller task, so a project with a beacon also needs `[sim] elf`. Without it the run is refused instead of putting nothing on the air.

A beacon with a `gatt` table accepts a connection. Discovery reports its UUIDs, reads return the current values, writes update them, and a notifiable characteristic reaches every subscribed central. A beacon without a table refuses the connection, as a real one would. Connection events are modelled: the first event follows the connect request by 7.5 ms, and each ATT exchange rides one 30 ms connection event, so discovery, reads and writes advance the host's clock.

## Packet radios

Three models own a packet medium instead of an IP network:

| Part | Attributes |
|---|---|
| `litz-nrf24l01` | `network`, `channel`, `rate`, `address`, `payload_size` |
| `litz-sx1276` | `network`, `frequency`, `sf`, `bandwidth`, `power` |
| `litz-at86rf233` | `network`, `channel`, `pan`, `address`, `extended_address`, `power` |

Two radios hear each other when their network and channel agree, whether they sit on one board or on two boards in one runner. A frame occupies the air for its own airtime; two frames whose airtimes overlap on one channel destroy each other, and only a completed frame can be read. There is no wall clock and no randomness, so the same calls deliver the same frames in the same order.

The nRF24L01 and SX1276 models answer the register sequences their real drivers send. The AT86RF233 speaks its register map and frame buffer and decodes IEEE 802.15.4 MAC frames: bad FCS bytes are dropped, a broadcast on another PAN is filtered, and a frame is readable only after its airtime. Security, information elements and hardware acknowledgements are not modelled.

The full attribute tables and the host calls behind them are in [Parts and boards](parts.md) and [File formats](formats.md). [Architecture](architecture.md) explains how `litz-net`, `litz-ble`, `litz-radio` and `litz-ieee802154` divide the work.
