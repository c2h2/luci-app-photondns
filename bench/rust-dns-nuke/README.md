# rust-dns-nuke

A UDP DNS stress/flood tool for load-testing a photondns instance (or any UDP
DNS server) directly. Pure Rust `std`, no dependencies, so it builds on an old
toolchain without fetching crates.

It spawns N worker threads, each with its own UDP socket (8 MB buffers, so the
generator itself does not drop answers), each keeping up to `--inflight`
queries outstanding at once. A new query goes out as each answer comes back,
so the window stays full. Names come from a built-in list of 20 or from a
domain file. The bundled `top1000.txt` is the Tranco top 1000.

It reports a per-second timeline, throughput, latency percentiles (overall and
per qtype), rcodes, timeouts, late answers, answers to the wrong question (a
forwarder mixing up IDs under load), and the domains that failed most. It exits
non-zero when the target "fails": loss over `--max-loss-pct`, any SERVFAIL or
send error, wrong-question answers beyond what late answers explain, or p99
over `--fail-p99-ms`. A final `RESULT {...}` JSON line is for scripts.

## Build

```sh
cargo build --release
```

Binary at `target/release/dnsnuke`.

## Usage

```sh
dnsnuke <host> <port> [flags]
```

| flag | default | meaning |
|------|---------|---------|
| `--duration S`      | 15       | flood length in seconds |
| `--workers N`       | ncpu     | worker threads (one socket each) |
| `--inflight K`      | 256      | queries kept outstanding per worker |
| `--timeout-ms M`    | 2000     | per-query timeout |
| `--domains FILE`    | built-in | one name per line, or Tranco `rank,domain` CSV |
| `--top N`           | all      | use only the first N names |
| `--qtypes LIST`     | `A`      | comma list, picked at random per query (`A,AAAA,HTTPS`, numbers ok) |
| `--once`            | off      | send every (domain, qtype) once instead of flooding: a cold pass |
| `--qps Q`           | flat out | total offered rate, for latency at a fixed load |
| `--random-sub`      | off      | prepend a random label so every query misses cache and hits upstream |
| `--fail-p99-ms M`   | 1000     | p99 budget for the verdict |
| `--max-loss-pct P`  | 0        | timeout budget for the verdict, in percent |
| `--report N`        | 15       | how many failing domains to list (0 = none) |
| `--no-timeline`     | off      | skip the per-second table |

Total in-flight cap is `workers * inflight`.

## Examples

Cold pass over the top 1000 (each name and type once, real upstream path):

```sh
dnsnuke 172.16.10.4 15533 --domains top1000.txt --qtypes A,AAAA --once \
        --workers 2 --inflight 8 --timeout-ms 10000 --fail-p99-ms 3000
```

Warm-cache flood over the same names (the local hot path), ramping load:

```sh
for c in "4 16" "8 64" "12 256"; do set -- $c
  dnsnuke 172.16.10.4 15533 --domains top1000.txt --qtypes A,AAAA \
          --workers $1 --inflight $2 --duration 10
done
```

Cache-busting (every query traverses an upstream: exercises forwarding,
hedging, failover and connection recovery). **Point the server at a local stub
upstream** (`../stubdns_hard.go`) for this, or you send millions of junk names
to a public resolver:

```sh
dnsnuke 127.0.0.1 15533 --domains top1000.txt --qtypes A,AAAA --random-sub \
        --workers 8 --inflight 64 --duration 20
```

Fixed offered load (latency without saturation, e.g. while killing an
upstream to watch failover in the timeline):

```sh
dnsnuke 127.0.0.1 15533 --domains top1000.txt --random-sub --qps 100000 \
        --workers 4 --inflight 64 --duration 30
```

Refresh the domain list: `./fetch-top.sh 1000 > top1000.txt`.

## Reading the verdict

`FAIL` here means "the target dropped queries or was slow under this load", not
"the server is broken". Under a flat-out flood some loss and elevated p99 are
expected once you pass saturation. A cold `--once` pass mostly measures the
upstream/WAN path, and its tail is dominated by slow or broken authoritative
servers in the long tail of the list (see the failing-domains table).

What matters for photondns is that after the run the daemon is still up, still
resolving, and no upstream is stuck DOWN: check `http://<host>:8053/stats` and
the `marked DOWN` / `recovered` lines in the log. During a cache-busting flood
upstreams should flip DOWN and recover within seconds, never wedge.

On loopback, `/proc/net/snmp` `RcvbufErrors` counts drops in every socket on
the host (server, stub and generator alike). To see which socket dropped,
look at the `d<N>` field of `ss -uanmp`.
