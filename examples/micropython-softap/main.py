# Pasted into the stock MicroPython REPL by `litz test` / `litz run`.
#
# The board is the access point: it starts a SoftAP with a DHCP server, and the
# virtual station of `[sim] wifi_sta` joins it. The station follows the board's
# beacons, authenticates and associates, and takes 192.168.4.2. No host network
# is involved, so the transcript is identical on a laptop and in CI.
import network
import time

ap = network.WLAN(network.AP_IF)
ap.active(True)
ap.config(essid="litz-ap", password="litz-pass", authmode=network.AUTH_WPA2_PSK)
print("litz: softap", ap.ifconfig()[0])

for _ in range(300):
    stations = ap.status("stations")
    if stations:
        print("litz: station", stations[0][0].hex(), stations[0][1])
        break
    time.sleep_ms(100)
else:
    print("litz: no station")
