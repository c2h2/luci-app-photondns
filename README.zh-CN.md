# photondns

[English](README.md) | **简体中文**

**Rust** 编写的高性能 DNS 转发器，为 OpenWrt 路由器设计，任何 Linux
环境都能跑得飞快。自带完整的 LuCI Web 界面（`luci-app-photondns`）。

**2.3 MB 静态二进制 · 运行内存约 5 MB · 零重编码转发 · 对冲式故障切换**

## 为什么快

- **零重编码路径** — 查询以原始报文字节转发（仅改写 2 字节 ID）；缓存命中
  直接字节拷贝并原地改写 ID/TTL，全程没有 DNS 报文重新序列化。
- **高并发架构** — tokio 多线程运行时；16 分片 LRU 缓存（`parking_lot`）；
  每上游无锁健康/延迟统计；Linux 下多 socket UDP 监听（`SO_REUSEPORT`）。
- **上游连接复用** — TCP/DoT 走 RFC 7766 持久连接流水线，DoH 走 HTTP
  keep-alive 连接池，UDP 共享 socket 按 ID 解复用。
- **对冲式故障切换** — 按健康度 + EWMA 延迟给上游排序；响应慢就并行竞速
  下一个上游；熔断器 + 主动探测把挂掉的上游踢出轮换。即使所有主上游全挂，
  客户端也不会看到 SERVFAIL。

## 性能实测 — 能到 10 万 QPS 吗？100 万呢？

使用自带的 `photonrbench` 测试（随机域名；冷测 = 全部缓存未命中、走完整
上游路径，热测 = 缓存命中）：

| 平台 | 场景 | 吞吐 | 延迟 |
|---|---|---|---|
| Apple M3 Pro（12 核），回环 | 单 UDP socket，20 万查询 | **约 105,000 qps** | p50 0.6 ms，p99 1.0 ms |
| Apple M3 Pro（12 核），回环 | 8 socket × 8 并行客户端 | 合计 **约 276,000 qps** | p50 1.5 ms |
| Ariaboard photonicat2（4×A55 路由器），本机 | 缓存命中 | **约 90,000 qps** | 平均 0.35 ms |

结论：**10 万+ QPS —— 没问题**，单个 UDP socket 就够，路由器级 ARM 硬件也
接近这个量级。笔记本上实测 **约 27.6 万 QPS**（压测端还和服务端抢同一颗
CPU，纯服务端上限更高）。**100 万 QPS 属于外推，尚未实测**：吞吐随
socket 数线性扩展（`SO_REUSEPORT`），多核服务器 + 独立压测机预计可达。
如果你测到了，欢迎提 issue 附上数据。

复现：

```sh
cargo build --release
./target/release/photondns -c config.toml            # 监听 127.0.0.1:15533
./target/release/photonrbench 127.0.0.1:15533 200000 64
# photonrbench [server:port] [数量] [并发]
# 环境变量：SUFFIX=<真实域名后缀>  WARM=0  SEED=<n>
```

冷测会走真实转发/故障切换路径 —— 除非你想把大量随机域名发给公共 DNS，
否则请把配置指向本地测试上游。

## 近期更新（2026 年 12 月）

- **国外 DNS 双通路**（新默认）— 国外查询经 `tcp://1.1.1.1` / `tcp://8.8.8.8`
  按代理规则走（Passwall）；该路径失败时（代理未运行、节点失效），改由直连 DoT
  访问同一组解析器（`tls://1.1.1.1`、`tls://8.8.8.8`，UCI `direct_upstream`）
  接管，优先于备用服务器。国内 DNS 仍直连。基于新增的按服务器 fwmark：
  在任意上游地址后加 `#mark=N`（`#mark=0` 可让已打标记分组中的某台服务器不打标记）。
  已有安装保留原有服务器配置；LuCI「上游」页会显示新选项。
- **备用上游按顺序兜底** — 无论分组策略如何，备用上游都按列表顺序、自适应对冲依次尝试，
  不再按延迟排序（以前在 `parallel` 下会同时发出，延迟最低的国内备用总是抢先应答）。

## 近期更新（2026 年 11 月）

- **缓存查找显示 IP 所属国家** — 每个应答 IP 显示国旗 emoji 和国家（悬停显示
  城市 / ASN），由浏览器向 ipwho.is 查询，ipinfo.io 兜底；内网与 Fake-IP
  198.18.0.0/15 地址只做标注、不外发。
  粘贴网址（`https://www.lilly.com/`）会自动提取主机名。
- **域名托管信息** — 缓存查找页面（及 `/zone?name=…`）显示域名所属区域、
  权威域名服务器及其服务商（Cloudflare、Route 53、阿里云解析、DNSPod、NS1 等，
  多服务商会全部列出），以及 CNAME 链和由此识别的 CDN（CloudFront、Akamai、
  Fastly、阿里云 / 腾讯云 / 百度 CDN 等）。没有 CNAME 的 Cloudflare 代理站点
  通过 Cloudflare 公布的 IP 段识别。
- **备用上游仅在真正超时时使用** — 备用上游（如挂在国外分组后的国内 DNS）
  不再与健康的主上游竞速；主上游返回 SERVFAIL/REFUSED 时也不会询问备用，
  国外域名不会泄露给它；仅当所有主上游不可用或超时时才接管。
- **问题域名不再误判上游故障** — 客户端查询得到 SERVFAIL/REFUSED 不再计入
  上游失败（健康探测仍计入）；超时仅在该上游期间未应答任何其他查询时才计入。
  以前一个客户端反复查询故障域名就可能让整个分组同时被标记为不可用。
- **缓存记录应答上游** — 每条缓存（含后台刷新与预热）都记录由哪个上游应答，
  缓存查找页面会显示。

## 近期更新（2026 年 7 月）

- **缓存查询页** — 新增 `/cachekeys` API 与 LuCI 页面：输入域名时
  按已缓存名称实时自动补全，缓存优先解析并显示应答、路由、
  剩余 TTL 与耗时。
- **局域网客户端名称解析** — 从 DHCP 租约（`dhcp.leases`，定时刷新）
  学习设备名，并支持手动固定列表；正反向（PTR）均可解析，
  裸名与 `.lan` 后缀名同时生效，不依赖 dnsmasq。
- **预热列表** — 保持一组域名（默认 YouTube/Google）始终处于已解析
  状态，首次访问不再冷未命中；可在 LuCI 中编辑。
- **IPv6（AAAA）处理模式** — `routing.aaaa_mode`：`allow`、
  `block_if_ipv4`（仅当同名存在 A 记录时拦截 AAAA）或 `block_all`。
- **TTL 倍增器** — `cache.ttl_multiply` 在最小/最大钳制前按倍数放大
  上游 TTL（如 5 倍把 TTL 90 变成 450）。
- **热路径性能** — 查询路径改用 FxHash、减少内存拷贝、`recvmmsg`
  批量收包、可选 mimalloc（`--features fastalloc`，musl 上收益显著）。
- **查询日志** — 新增协议列（UDP/TCP/DoH）、表格更紧凑、3 秒内重复
  查询自动分组；`log.file` 留空可只记内存日志。
- **高级参数进 LuCI** — `udp_sockets`、`tcp_idle_timeout`、
  `prefetch_margin`、`prefetch_min_hits`、`hosts_ttl`、`block_special`、
  `block_private_ptr` 全链路（UCI、init.d、两版 LuCI）可配；
  缓存默认容量统一为 65536 条。
- **DoH 服务端** — 新增 `[server] doh_listen`，按 RFC 8484 提供
  DNS-over-HTTPS（GET `?dns=` / POST `application/dns-message`）。
  两种部署方式：纯 HTTP 挂在反向代理后面
  （Caddy：`reverse_proxy /dns-query 127.0.0.1:8054`），或配置
  `doh_cert`/`doh_key` PEM 文件由 photondns 直接提供 HTTPS。
  UDP / TCP 监听现在可分别开关（`server.udp` / `server.tcp`），
  LuCI 界面同步支持。
- **失败重试** — 首轮对冲全部快速失败（连接重置、REFUSED）时，
  在同一总超时内对全部上游（含备用）再跑一轮。
- **serve-stale 可靠性修复** — 修复两处会让缓存条目永久卡在
  “刷新中”状态的泄漏（导致持续返回越来越旧的过期数据）；
  刷新结果不可缓存（如 TTL 0）时改为直接淘汰旧条目。
- **故障切换调优** — 健康探测超时由固定 1.5 秒改为跟随组查询超时，
  高延迟国际上游不再因瞬时抖动被联动标记下线；
  默认查询超时 2000 → 5000 毫秒。
- **默认配置** — 广告拦截默认关闭。
- **版本号** — 构建时自动嵌入 `0.x.z-rN`（N = git 提交数）。
- **`/resolve` API + 测试页** — 走真实解析管线的 dig 风格 JSON 诊断。
- **Release 附带独立二进制** — CI 现在额外发布静态编译的独立二进制
  （`photondns-<ver>-<arch>-linux-musl`，aarch64/x86_64/armv7/riscv64），
  无需 OpenWrt，任何 Linux 发行版可直接运行，配合 systemd 或
  `run_standalone.sh` 使用。
- **新工具** — `run_standalone.sh`（本机一键构建运行）、
  `tools/tricky-tests.sh`（26 项边界用例实测）、
  `tools/compare-dns.py`（随机域名与独立 DoH 参照源交叉比对）。

## 功能

- UDP + TCP + **DoH 服务端**（RFC 8484）监听，均可单独开关；DoH 可挂在
  反向代理（Caddy/nginx）后面或用 PEM 证书原生 TLS。上游支持 `udp://`、
  `tcp://`、`tls://`（DoT）、`https://`（DoH），DoT/DoH 域名自动
  bootstrap 解析
- 缓存：容量可配（默认 65536 条）、TTL 钳制与倍增、**过期兜底
  （serve-stale）**、**热点预取**、**预热列表**、重启后持久化、
  实时缓存查询页（同时显示分流原因：命中哪条规则、完全 / 后缀匹配、
  自定义规则还是国内 / 广告列表，并并排对比该分组所有上游的速度，`/compare`）
- 故障切换策略：`race`（默认）、`fastest`、`parallel`、`sequential`、
  `random`；自适应对冲延迟、熔断器、主动健康探测
- 规则：hosts、拦截（NXDOMAIN）、重定向、本地域名分流
- **局域网客户端名称**（DHCP 租约 + 固定列表，正反向 PTR），
  IPv6（AAAA）处理模式：放行 / 有 IPv4 则拦截 / 全部拦截
- **国内 / 国外分流** — 一键下载 dnsmasq-china-list（约 11 万域名），
  大陆域名走本地组，其余走主组
- **按分组或按服务器绕过代理** — 上游套接字可打上 `SO_MARK` 标记，
  同一路由器上的透明代理（Passwall / Passwall2 放行标记 0xff）即直连发出，
  无需配置代理规则：整个分组用 `so_mark`，单台服务器用地址后缀
  （`tls://1.1.1.1#mark=255`）。UCI `upstream_direct` / `local_direct` +
  `direct_mark`（默认 255）。默认：国内 DNS 直连；国外 DNS 走代理，
  并以直连 DoT 服务器（`direct_upstream`）作为兜底通路
- **广告拦截**，列表自动更新（anti-AD、AdRules、hosts 格式）
- LuCI **实时查询日志**（客户端、域名、路由、上游、延迟）
- 特殊 TLD（`.local`/`.lan`）与内网 PTR 保护，可选拒绝 HTTPS/SVCB
  type-65 查询
- HTTP JSON API：`/stats`、`/flush`、`/log`、`/health`、`/version`、
  `/cachekeys`（缓存实时自动补全）、`/compare?name=…&type=…`（向分组内
  所有上游同时查询，对比延迟与应答）、
  `/resolve?name=…&type=…`（dig 风格诊断，显示路由与胜出上游）
- 双语 LuCI 应用（English / 简体中文）：实时仪表盘、设置、规则编辑器、
  日志查看器；支持 dnsmasq 接管与防火墙 DNS 劫持

## 快速开始

独立运行（一条命令：自动构建并生成演示配置，含 DoT 上游与
`127.0.0.1:8054` 上的纯 HTTP DoH 监听）：

```sh
./run_standalone.sh                          # Ctrl-C 停止
dig @127.0.0.1 -p 15533 example.com
```

或手动：

```sh
cargo build --release
./target/release/photondns -c config.toml    # -t 校验配置
```

```toml
[server]
listen = ["0.0.0.0:15533"]
udp = true
tcp = true
doh_listen = "127.0.0.1:8054"   # "" 表示关闭；配 doh_cert/doh_key 则原生 TLS

[cache]
size = 65536
serve_stale = true

[[group]]
name = "main"
strategy = "race"
upstreams = ["udp://223.5.5.5", "udp://223.6.6.6", "udp://119.29.29.29"]
backups = ["tls://8.8.8.8"]
```

国内 / 国外分流 + 国外双通路，即 OpenWrt 包默认生成的配置
（china-list 中的域名走 `local`，其余走 `main`）：

```toml
[routing]
china_list_file = "/etc/photondns/china_list.txt"

[[group]]
name = "main"
strategy = "parallel"
upstreams = ["tcp://1.1.1.1", "tcp://8.8.8.8"]   # 按代理规则走
# 按此顺序尝试：直连 DoT（标记 255 = Passwall 放行），再国内兜底
backups = ["tls://1.1.1.1#mark=255", "tls://8.8.8.8#mark=255", "tls://223.5.5.5"]

[[group]]
name = "local"
upstreams = ["udp://223.5.5.5", "udp://223.6.6.6"]
so_mark = 255                                    # 整个分组直连
```

要把 DoH 端点发布给浏览器使用，可以用 Caddy 反向代理：

```
dns.example.com {
    reverse_proxy /dns-query 127.0.0.1:8054
}
```

或直接原生 TLS：设置 `doh_cert = "/path/fullchain.pem"`、
`doh_key = "/path/key.pem"`，然后
`curl --doh-url https://dns.example.com/dns-query https://example.org`。

OpenWrt——预编译包（推荐）。每个
[release](https://github.com/c2h2/luci-app-photondns/releases) 都附带
`.ipk`（opkg，≤ 24.10）与 `.apk`（apk，≥ 25.12）包，覆盖 aarch64、x86_64、
armv7、riscv64 四种架构，外加两个与架构无关的 LuCI 应用：

```sh
# opkg（OpenWrt ≤ 24.10）——按架构选择
opkg install photondns_*_aarch64_generic.ipk luci-app-photondns_*_all.ipk
# apk（OpenWrt ≥ 25.12）
apk add --allow-untrusted photondns_*_aarch64_generic.apk luci-app-photondns_*_all.apk
uci set photondns.main.enabled=1; uci commit photondns; /etc/init.d/photondns restart
```

OpenWrt——从源码构建并通过 SSH 部署：

```sh
cargo zigbuild --release --target aarch64-unknown-linux-musl
./deploy.sh root@192.168.1.1
ssh root@192.168.1.1 'uci set photondns.main.enabled=1; uci commit photondns; /etc/init.d/photondns restart'
dig @192.168.1.1 -p 15533 example.com
```

然后打开 LuCI → 服务 → photondns。开启 *DNS 转发* 即可接管系统解析
（dnsmasq 原配置会自动备份并在关闭时恢复）。

## 在 photonicat2 上安装

Ariaboard **photonicat2** 是基于 OpenWrt 的路由器，四核 Cortex-A55（RK3568），
即 **aarch64**，软件包架构为 `aarch64_generic`。上面表格里约 90,000 qps 的本机
成绩就是在这台设备上测的。

先 SSH 登录（用你自己盒子的 LAN 地址，没改过就是出厂地址），确认固件用的是哪个
包管理器——这决定装 `.ipk` 还是 `.apk`：

```sh
ssh root@192.168.1.1
opkg --version 2>/dev/null || apk --version   # opkg = OpenWrt ≤ 24.10，apk = ≥ 25.12
```

然后直接在盒子上拉取 release 并安装。**opkg** 固件：

```sh
V=1.2.1; B=https://github.com/c2h2/luci-app-photondns/releases/download/v$V
cd /tmp
wget "$B/photondns_${V}_aarch64_generic.ipk" "$B/luci-app-photondns_${V}_all.ipk"
opkg update                     # 必须，否则 LuCI 应用的依赖装不上
opkg install ./photondns_${V}_aarch64_generic.ipk ./luci-app-photondns_${V}_all.ipk
```

**apk** 固件（OpenWrt ≥ 25.12）——同样的文件，换成 `.apk`：

```sh
V=1.2.1; B=https://github.com/c2h2/luci-app-photondns/releases/download/v$V
cd /tmp
wget "$B/photondns_${V}_aarch64_generic.apk" "$B/luci-app-photondns_${V}_all.apk"
apk update
apk add --allow-untrusted ./photondns_${V}_aarch64_generic.apk ./luci-app-photondns_${V}_all.apk
```

启用并启动：

```sh
uci set photondns.main.enabled=1; uci commit photondns
/etc/init.d/photondns enable; /etc/init.d/photondns restart
nslookup example.com 127.0.0.1 -port=15533     # 或：dig @127.0.0.1 -p 15533 example.com
```

打开 LuCI → 服务 → photondns，开启 *DNS 转发*，路由器就会把 photondns 作为系统
解析器下发给客户端（dnsmasq 原配置会备份，关闭时自动恢复）。

补充：

- LuCI 应用依赖 `curl`、`rpcd`、`rpcd-mod-ucode`，务必先 `opkg update` /
  `apk update`，否则会因依赖未解析而安装失败。
- 如果固件的 LuCI 太旧、不支持 JS 客户端，改装
  `luci-app-photondns-compat_${V}_all.ipk`（传统 Lua/CBI 界面）。
- 如果设备上的 `wget` 不支持 HTTPS，就在电脑上下载好，再
  `scp *.ipk root@192.168.1.1:/tmp/`。
- 从源码构建：`deploy.sh` 的默认目标就是 `aarch64-unknown-linux-musl`，所以
  `cargo zigbuild --release --target aarch64-unknown-linux-musl && ./deploy.sh root@192.168.1.1`
  即可把守护进程和 LuCI 应用一并推送过去。

## 仓库结构

```
src/                       Rust 源码（服务端、缓存、上游、故障切换、路由、API）
src/bin/photonbench.rs     单域名 UDP 压测器
src/bin/photonrbench.rs    随机化并行基准测试
openwrt/photondns/         OpenWrt 软件包 Makefile（SDK 构建）
openwrt/luci-app-photondns/         LuCI 应用（JS + ucode rpcd、UCI 配置、procd 启动脚本）
openwrt/luci-app-photondns-compat/  面向旧固件的 Lua/CBI 兼容版 LuCI 应用
deploy.sh                  通过 SSH 直接部署到设备
run_standalone.sh          本地构建并用生成的配置运行
tools/tricky-tests.sh      针对线上服务器的边界用例测试集
tools/compare-dns.py       与独立 DoH 参考源交叉核对应答
```

## 许可证

GPL-3.0-only。
