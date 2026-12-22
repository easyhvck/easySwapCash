# EasySwapCash

English | [简体中文](README_CN.md)

A self-hosted web console for managing Monero (XMR) wallets and privacy-oriented fund flows, backed by your own Monero node.

EasySwapCash runs on a single Linux server. It operates a local `monerod` node and a pool of `monero-wallet-rpc` workers, and provides a bilingual (English / Chinese) web interface for creating wallets, receiving and sending XMR, and tracking every background operation.

## Features

- **XMR wallet manager**: generate new wallets or restore from a 25-word mnemonic seed with a chosen restore height; rename wallets and add notes; receive, send and sweep; view incoming transfers and full transaction history; rescan from the restore height.
- **Fund-flow projects**: guided, step-by-step workflow (environment setup → fund allocation → swap out → destroy) that splits funds across multiple target wallets.
- **Encrypted vault**: wallet credentials are encrypted with AES-256-GCM. The data key is wrapped by a key derived from your master password with Argon2id; the master password itself is never stored.
- **Secure destruction**: destroying a project erases its wallet files (`shred` where available) and removes associated records.
- **Own node, no third-party wallet backend**: a local pruned `monerod` with sync monitoring, disk-space and stall detection, plus an optional pool of remote nodes.
- **Task center**: every wallet-rpc operation runs as a queued background job with live progress, ETA and logs.
- **Error logs** and a **privacy model** page explaining how Monero's ring signatures, stealth addresses and RingCT protect transactions.
- **Bilingual UI**: switch between English and Chinese from the top-right corner.

## Architecture (Web Only on Local Control Plane; Headless Remote Nodes)

| Component | Stack & Role |
| --- | --- |
| Local Control Plane (Sole Web UI) | `local/` four-zone isolation: `local-host` (Axum + Turso WAL + Argon2id/AES-256-GCM vault + controlled egress) + sandboxed `local-sandbox` (Dioxus 0.7 Light-Mode Web console), bound strictly to `127.0.0.1:9016` |
| Remote Functional Nodes (No Web) | `remote/node_setup.sh`: headless pruned `monerod` (+ optional loopback `monero-wallet-rpc`). Zero Node.js, zero frontend build, zero public Web port |
| Single Entrypoint | Root `main.py` (Python stdlib only: `python3 main.py` / `python3 main.py --stop`; never auto-deploys to remote hosts) |

```
main.py                    Sole local launcher (external build + OS sandbox + atomic DB backup)
local/run/source_code/     Rust workspace (shared / host/func / sandbox/func / sandbox/font)
remote/node_setup.sh       Headless Linux Monero node setup & diagnostics (zero Web UI)
```

## Quick start

### 1. Local Web Console (Sole Web Entry)

```bash
python3 main.py          # Build & launch local four-zone console on http://127.0.0.1:9016
python3 main.py --stop   # Stop local services and clean up sockets
```

### 2. Remote Linux Headless Node (Monero RPC Only, No Web)

Copy `remote/node_setup.sh` to your Ubuntu/Debian server and run manually:

```bash
bash node_setup.sh                   # Pruned monerod on 127.0.0.1:18081
bash node_setup.sh --with-wallet-rpc # Optional loopback monero-wallet-rpc on 127.0.0.1:18083
bash node_setup.sh status            # Sync, peers/spans, disk & OOM diagnostics
bash node_setup.sh fix-sync 500      # Pop blocks and restart monerod if stalled
bash node_setup.sh stop              # Stop remote Monero services
```

Connect from your local machine over an SSH tunnel (recommended, zero public RPC exposure):

```bash
ssh -N -L 18081:127.0.0.1:18081 -L 18083:127.0.0.1:18083 <user>@<remote-node-ip>
```

Or register a private-network / WireGuard / HTTPS reverse-proxy endpoint directly in `monero.nodes` inside your external `config.json` (for example `http://10.8.0.2:18081`).

## Configuration

`config.json` (created from `config.example.json`, never committed):

| Key | Description |
| --- | --- |
| `listen` | HTTP port (default `3000`) |
| `auth.username` / `auth.password` | Login credentials for the web console. **Change the defaults.** |
| `monero.daemon_rpc_url` | `monerod` RPC endpoint |
| `monero.wallet_rpc_url` | Base URL for wallet-rpc workers |
| `monero.nodes` | Node pool shown on the Node page |
| `monero.wallet_workers` | Number of parallel wallet-rpc workers (default `3`) |
| `swap` | List of swap providers displayed in the swap step |

## Security notes

- The web console uses HTTP Basic authentication. Do not expose it to the public internet directly; put it behind a VPN, SSH tunnel, or an HTTPS reverse proxy with additional access control.
- Back up mnemonic seeds offline. Losing the master password makes encrypted wallet credentials unrecoverable.
- `config.json`, `data/`, wallet files and the database are excluded by `.gitignore`. Review your commits before pushing.

## Disclaimer

This software is provided as-is, for self-custody and educational purposes. You are solely responsible for your funds and for complying with the laws and regulations of your jurisdiction. Always test with small amounts first.

## License

Add a license of your choice (for example MIT) before publishing.
