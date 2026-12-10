# photondns

**English** | [简体中文](README.zh-CN.md)

High-performance DNS forwarder written in **Rust**, built for OpenWrt routers
and fast anywhere Linux runs. Ships with a full LuCI web UI
(`luci-app-photondns`).

**2.3 MB static binary · ~5 MB RSS · zero re-encode forwarding · hedged failover**

## Why it's fast

- **Zero re-encode path** — queries are forwarded as raw wire bytes (only the
  2-byte ID is patched); cached answers are byte-copied with in-place ID/TTL
  patching. No DNS message re-serialization anywhere.
- **High concurrency by design** — tokio multi-threaded runtime, sharded LRU
  cache (16 shards, `parking_lot`), lock-free per-upstream health/latency
  stats, multi-socket UDP listeners (`SO_REUSEPORT`) on Linux.
- **Multiplexed upstreams** — RFC 7766 pipelining over persistent TCP/DoT
  connections, HTTP keep-alive pool for DoH, shared UDP sockets with ID
  demultiplexing.
- **Hedged failover** — upstreams ranked by health + EWMA latency; slow
  answers are raced against the next-best upstream, circuit breaker + active
  prober take dead upstreams out of rotation. No client-visible SERVFAIL,
  even with every primary upstream dead.

## Benchmarks — can it do 100k qps? 1M?

Measured with the bundled `photonrbench` (random domains, cold pass = cache
misses through the full upstream path, warm pass = cache hits):

| platform | scenario | throughput | latency |
|---|---|---|---|
| Apple M3 Pro (12C), loopback | single UDP socket, 200k queries | **~105,000 qps** | p50 0.6 ms, p99 1.0 ms |
| Apple M3 Pro (12C), loopback | 8 sockets × 8 parallel clients | **~276,000 qps** aggregate | p50 1.5 ms |
| Ariaboard photonicat2 (4×A55 router), on-device | cached lookups | **~90,000 qps** | avg 0.35 ms |

So: **100k+ qps — yes**, on a single UDP socket, even router-class ARM
hardware gets close. **~276k qps** measured on a laptop *with the load
generator competing for the same 12 cores* — the server alone goes higher.
**1M qps is extrapolation, not yet measured**: throughput scales per-socket
(`SO_REUSEPORT` fan-out is linear until CPU saturation), so a many-core
server with dedicated load generators is projected to reach it. If you
measure it, open an issue with numbers.

Reproduce:

```sh
cargo build --release
./target/release/photondns -c config.toml            # listen 127.0.0.1:15533
./target/release/photonrbench 127.0.0.1:15533 200000 64
# photonrbench [server:port] [count] [concurrency]
# env: SUFFIX=<real-domain>  WARM=0  SEED=<n>
```

The cold pass exercises the real forwarding/failover path — point the config
at a local stub upstream unless you want to send N random domains to a
public resolver.

## Recent changes (December 2026)

- **Two pathways to overseas DNS** (new default) — overseas queries go
  `tcp://1.1.1.1` / `tcp://8.8.8.8` through your proxy rules (Passwall); if
  that path fails (proxy down, node dead), direct DoT to the same resolvers
  (`tls://1.1.1.1`, `tls://8.8.8.8`, UCI `direct_upstream`) takes over, ahead
  of the backup servers. China DNS stays direct. Built on a new per-server
  fwmark: append `#mark=N` to any upstream address (`#mark=0` forces one
  server unmarked inside a marked group). Existing installs keep their saved
  servers; the LuCI Upstreams tab shows the new fields.
- **Backups are an ordered chain** — backups are tried in the listed order
  with adaptive hedging, whatever the group strategy, instead of being
  latency-sorted (under `parallel` they all fired at once, so a fast domestic
  backup always beat the one you listed first).

## Recent changes (November 2026)

- **IP country on Cache Lookup** — every answer IP shows a country flag
  emoji and country (city / ASN on hover), looked up by the browser at
  ipwho.is with ipinfo.io as fallback; private and fake-IP 198.18.0.0/15
  addresses are labelled, not sent.
  Pasted URLs (`https://www.lilly.com/`) are reduced to their host name.
- **Who hosts a domain** — the Cache Lookup page (and `/zone?name=…`) finds
  the DNS zone, its authoritative nameservers and the provider behind them
  (Cloudflare, Route 53, Alibaba Cloud DNS, DNSPod, NS1, ...; multi-provider
  zones list each), plus the CNAME chain and the CDN it reveals (CloudFront,
  Akamai, Fastly, Alibaba / Tencent / Baidu CDN, ...). Cloudflare-proxied
  sites without a CNAME are recognised by Cloudflare's published IP ranges.
- **Backups only on real timeouts** — backup upstreams (e.g. a China DNS
  behind the overseas group) no longer race healthy primaries and are never
  asked when a primary answers SERVFAIL/REFUSED, so overseas names are not
  leaked to them; they take over only when every primary is down or times
  out.
- **No false "down" from broken names** — a SERVFAIL/REFUSED for a client
  query no longer counts against the upstream (the health probe still
  does), and a timeout counts only if that upstream answered nothing else
  meanwhile. Before, one client hammering a lame domain could take a whole
  group down at once.
- **Cache remembers its upstream** — every cache entry (incl. background
  refreshes and prewarm) records which upstream answered; the Cache Lookup
  page shows it.

## Recent changes (July 2026)

- **Cache lookup page** — new `/cachekeys` API and LuCI page: type a domain
  with live autocomplete against cached names, then a cache-first resolve
  shows the answers, route, TTL left and timing.
- **LAN client names** — resolve DHCP clients by name (learned from
  `dhcp.leases`, refreshed live) plus a manual pin file for devices that don't
  advertise one; forward and reverse (PTR), bare and under a `.lan`-style
  suffix, no dnsmasq involvement.
- **Prewarm list** — keep a list of domains (default: YouTube/Google) always
  resolved so a first visit is never a cold miss; editable in LuCI.
- **IPv6 (AAAA) modes** — `routing.aaaa_mode`: `allow`, `block_if_ipv4`
  (suppress AAAA only when the name also has an A record) or `block_all`.
- **TTL multiplier** — `cache.ttl_multiply` scales upstream TTLs before the
  min/max clamp (e.g. 5× turns TTL 90 into 450).
- **Hot-path perf** — FxHash on the lookup path, fewer copies, `recvmmsg`
  UDP batching, optional mimalloc (`--features fastalloc`; big win on musl).
- **Query log** — protocol column (UDP/TCP/DoH), denser table, repeated
  queries grouped within 3 s; memory-only daemon logging (empty `log.file`).
- **Advanced knobs in LuCI** — `udp_sockets`, `tcp_idle_timeout`,
  `prefetch_margin`, `prefetch_min_hits`, `hosts_ttl`, `block_special`,
  `block_private_ptr` are now exposed end-to-end (UCI, init.d, both LuCI
  apps); default cache size is 65536 entries everywhere.
- **DoH server** — new `[server] doh_listen` serves RFC 8484
  (GET `?dns=` / POST `application/dns-message`) alongside UDP/TCP.
  Two hosting modes: plain HTTP behind a TLS reverse proxy
  (Caddy: `reverse_proxy /dns-query 127.0.0.1:8054`) or native HTTPS with
  `doh_cert`/`doh_key` PEM files. UDP and TCP listeners are now individually
  toggleable (`server.udp` / `server.tcp`), all exposed in LuCI too.
- **Retry round** — when an entire first hedged round fails fast (resets,
  REFUSED), one retry runs over the full upstream set *including backups*
  within the same overall deadline. Previously `parallel` groups could
  SERVFAIL without ever trying their backups.
- **Serve-stale reliability** — fixed two leaks that could leave a cache
  entry permanently flagged as "refresh in progress" (it would then serve
  ever-older stale data until full expiry); a refresh that returns an
  uncacheable answer (e.g. TTL 0) now evicts the stale entry instead.
- **Failover tuning** — the health prober now uses the group's query timeout
  (was a hardcoded 1.5 s), so high-latency international upstreams no longer
  flap DOWN on brief spikes; default query timeout raised 2000 → 5000 ms.
- **Defaults** — ad blocking is now off by default in the packaged config.
- **Versioning** — builds are stamped `0.x.z-rN` (N = git commit count),
  reported by `-V`, `/version` and `/stats`.
- **`/resolve` API + test page** — dig-like JSON diagnostics through the real
  pipeline: route taken, winning upstream, rcode, answers, latency.
- **Standalone binaries in releases** — CI now also attaches each daemon
  build as a plain static binary (`photondns-<ver>-<arch>-linux-musl`,
  aarch64/x86_64/armv7/riscv64) — no OpenWrt needed, runs on any Linux
  distro; pairs with a plain systemd unit or `run_standalone.sh`.
- **New tooling** — `run_standalone.sh` (build & run locally with a generated
  config, no OpenWrt needed), `tools/tricky-tests.sh` (26 edge-case checks
  against a live server: 0x20 case echo, TC→TCP fallback, negative cache,
  special-TLD/PTR blocking, bursts...), `tools/compare-dns.py` (resolve N
  random Tranco domains via independent DoH references and via your server,
  store both result sets, grade mismatches with PTR-based CDN detection).

## Features

- UDP + TCP + **DoH server** (RFC 8484) listeners, each toggleable; DoH runs
  plain-HTTP behind a reverse proxy (Caddy/nginx) or native TLS with a PEM
  cert. Upstreams: `udp://`, `tcp://`, `tls://` (DoT), `https://` (DoH) with
  bootstrap resolution
- Cache: configurable size (default 65536 entries), TTL clamping + multiplier,
  **serve-stale**, **prefetch**, **prewarm list**, persistence across
  restarts, live cache lookup page that also explains the routing decision
  (which rule matched: exact / suffix, own rule file vs China list / ad list)
  and races every upstream of the group side by side (`/compare`)
- Failover strategies: `race` (default), `fastest`, `parallel`,
  `sequential`, `random`; adaptive hedge delay, circuit breaker, health prober
- Rules: hosts, block (NXDOMAIN), redirect, local-domain routing
- **LAN client names** from DHCP leases + pin file (forward + reverse PTR),
  IPv6 (AAAA) handling modes: allow / block-if-IPv4 / block-all
- **China / non-China split DNS** — one click downloads the
  dnsmasq-china-list (~110k domains); mainland domains resolve via your local
  group, everything else via the main group
- **Proxy bypass per group or per server** — upstream sockets can carry an
  `SO_MARK` fwmark so a transparent proxy on the same router (Passwall /
  Passwall2 skip mark 0xff) sends them direct without any proxy rules: a
  whole group via `so_mark`, one server via an address suffix
  (`tls://1.1.1.1#mark=255`). UCI `upstream_direct` / `local_direct` +
  `direct_mark` (default 255). Defaults: China DNS direct; overseas DNS
  through the proxy, with direct DoT servers (`direct_upstream`) as the
  fallback pathway
- **Ad blocking** with auto-updated lists (anti-AD, AdRules, hosts format)
- **Live query log** in LuCI (client, domain, route, upstream, latency)
- Special-TLD (`.local`/`.lan`) and private-PTR protection, optional
  HTTPS/SVCB type-65 rejection
- HTTP JSON API: `/stats`, `/flush`, `/log`, `/health`, `/version`,
  `/cachekeys` (live cache autocomplete), `/compare?name=…&type=…` (ask
  every upstream of the routed group, latency + answers),
  `/resolve?name=…&type=…` (dig-like diagnostics with route + upstream)
- Bilingual LuCI app (English / 简体中文): live dashboard, settings, rule
  editor, log viewer; dnsmasq takeover and firewall DNS hijack options

## Quick start

Standalone (one command — builds if needed, generates a demo config with DoT
upstreams and a plain-HTTP DoH listener on `127.0.0.1:8054`):

```sh
./run_standalone.sh                          # Ctrl-C to stop
dig @127.0.0.1 -p 15533 example.com
```

Or manually:

```sh
cargo build --release
./target/release/photondns -c config.toml    # -t to validate config
```

```toml
[server]
listen = ["0.0.0.0:15533"]
udp = true
tcp = true
doh_listen = "127.0.0.1:8054"   # "" = off; add doh_cert/doh_key for native TLS

[cache]
size = 65536
serve_stale = true

[[group]]
name = "main"
strategy = "race"
upstreams = ["udp://223.5.5.5", "udp://223.6.6.6", "udp://119.29.29.29"]
backups = ["tls://8.8.8.8"]
```

Split DNS with two overseas pathways, as the OpenWrt package generates by
default (China-list domains go to `local`, everything else to `main`):

```toml
[routing]
china_list_file = "/etc/photondns/china_list.txt"

[[group]]
name = "main"
strategy = "parallel"
upstreams = ["tcp://1.1.1.1", "tcp://8.8.8.8"]   # follows the proxy rules
# tried in this order: direct DoT (mark 255 = Passwall bypass), then domestic
backups = ["tls://1.1.1.1#mark=255", "tls://8.8.8.8#mark=255", "tls://223.5.5.5"]

[[group]]
name = "local"
upstreams = ["udp://223.5.5.5", "udp://223.6.6.6"]
so_mark = 255                                    # whole group direct
```

To publish the DoH endpoint for browsers, either front it with Caddy:

```
dns.example.com {
    reverse_proxy /dns-query 127.0.0.1:8054
}
```

or serve TLS natively: `doh_cert = "/path/fullchain.pem"`,
`doh_key = "/path/key.pem"`, then
`curl --doh-url https://dns.example.com/dns-query https://example.org`.

OpenWrt — prebuilt packages (recommended). Each
[release](https://github.com/c2h2/luci-app-photondns/releases) ships
`.ipk` (opkg, ≤ 24.10) and `.apk` (apk, ≥ 25.12) for aarch64, x86_64, armv7,
and riscv64, plus the two arch-independent LuCI apps:

```sh
# opkg (OpenWrt ≤ 24.10) — pick your arch
opkg install photondns_*_aarch64_generic.ipk luci-app-photondns_*_all.ipk
# apk (OpenWrt ≥ 25.12)
apk add --allow-untrusted photondns_*_aarch64_generic.apk luci-app-photondns_*_all.apk
uci set photondns.main.enabled=1; uci commit photondns; /etc/init.d/photondns restart
```

OpenWrt — build + deploy from source over SSH:

```sh
cargo zigbuild --release --target aarch64-unknown-linux-musl
./deploy.sh root@192.168.1.1
ssh root@192.168.1.1 'uci set photondns.main.enabled=1; uci commit photondns; /etc/init.d/photondns restart'
dig @192.168.1.1 -p 15533 example.com
```

Then open LuCI → Services → photondns. Enable *DNS Forward* to make it the
system resolver (dnsmasq settings are backed up and restored).

## Install on a Photonicat 2

The Ariaboard **photonicat2** is an OpenWrt-based router with a quad-core
Cortex-A55 (RK3568), i.e. **aarch64** → package arch `aarch64_generic`. It is
the device the ~90,000 qps on-device number above was measured on.

SSH in (use your box's LAN address; the stock one if you never changed it) and
check which package manager the firmware has — that decides `.ipk` vs `.apk`:

```sh
ssh root@192.168.1.1
opkg --version 2>/dev/null || apk --version   # opkg = OpenWrt ≤ 24.10, apk = ≥ 25.12
```

Then pull the release straight onto the box and install. **opkg** firmware:

```sh
V=1.2.1; B=https://github.com/c2h2/luci-app-photondns/releases/download/v$V
cd /tmp
wget "$B/photondns_${V}_aarch64_generic.ipk" "$B/luci-app-photondns_${V}_all.ipk"
opkg update                     # needed so the LuCI app's deps resolve
opkg install ./photondns_${V}_aarch64_generic.ipk ./luci-app-photondns_${V}_all.ipk
```

**apk** firmware (OpenWrt ≥ 25.12) — same files, `.apk` extension:

```sh
V=1.2.1; B=https://github.com/c2h2/luci-app-photondns/releases/download/v$V
cd /tmp
wget "$B/photondns_${V}_aarch64_generic.apk" "$B/luci-app-photondns_${V}_all.apk"
apk update
apk add --allow-untrusted ./photondns_${V}_aarch64_generic.apk ./luci-app-photondns_${V}_all.apk
```

Enable and start it:

```sh
uci set photondns.main.enabled=1; uci commit photondns
/etc/init.d/photondns enable; /etc/init.d/photondns restart
nslookup example.com 127.0.0.1 -port=15533     # or: dig @127.0.0.1 -p 15533 example.com
```

Open LuCI → Services → photondns, then turn on *DNS Forward* so the router
hands out photondns instead of dnsmasq (the dnsmasq config is backed up and
restored when you turn it off).

Notes:

- The LuCI app depends on `curl`, `rpcd` and `rpcd-mod-ucode`; `opkg update` /
  `apk update` first, or the install fails on unresolved deps.
- If the firmware's LuCI is too old for the JS client, install
  `luci-app-photondns-compat_${V}_all.ipk` instead (legacy Lua/CBI UI).
- If `wget` on the device can't do HTTPS, download on your laptop and
  `scp *.ipk root@192.168.1.1:/tmp/` instead.
- Building from source instead: `aarch64-unknown-linux-musl` is already
  `deploy.sh`'s default target, so
  `cargo zigbuild --release --target aarch64-unknown-linux-musl && ./deploy.sh root@192.168.1.1`
  pushes daemon + LuCI app over SSH.

## Repository layout

```
src/                       Rust sources (server, cache, upstreams, failover, router, API)
src/bin/photonbench.rs     single-domain UDP load generator
src/bin/photonrbench.rs    randomized parallel benchmark
openwrt/photondns/         OpenWrt package Makefile (SDK build)
openwrt/luci-app-photondns/         LuCI app (JS + ucode rpcd, UCI schema, procd init)
openwrt/luci-app-photondns-compat/  legacy Lua/CBI LuCI app for old firmware
deploy.sh                  direct-to-device deployment over SSH
run_standalone.sh          build & run locally with a generated config
tools/tricky-tests.sh      edge-case battery against a live server
tools/compare-dns.py       cross-check answers vs independent DoH references
```

## License

GPL-3.0-only.
