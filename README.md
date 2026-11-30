# nfse-cli

Issues NFS-e through the Emissor Nacional from the command line, signing
with an A3 token. Built on [libnfse](../libnfse).

## Quick start

```bash
$ nfse --production --submit < full.json
```

This generates a local statement of provided service (DPS) from an input JSON,
signs it with the A3 token through OpenSC and submits the document to RFB. If
successful, it outputs the resulting NFS-e XML to `stdout`.

A typical monthly run reuses last month's NFS-e and only changes the amounts:

```bash
$ echo '{"serv":{"comExt":{"vServMoeda":1000}},"valores":{"vServPrest":{"vServ":5500.00}}}' \
    | nfse --reuse last.xml --today --submit --xml-outfile --pdf-outfile
```

## Dependencies

### Rust

A stable toolchain, 1.85 or newer (edition 2024; `rustup update`). The
library is a path dependency: keep `libnfse` next to this checkout
(`../libnfse`). Build with `cargo build --release`; the binary is
`target/release/nfse`.

### OpenSSL 3 (build time)

TLS goes through OpenSSL 3, linked by the `openssl-sys` crate, which needs the
headers and `pkg-config` (or `OPENSSL_DIR`) when building.

- macOS: `brew install openssl@3 pkg-config`, then

    ```bash
    export OPENSSL_DIR="$(brew --prefix openssl@3)"
    ```

    Put it in your shell profile; the binary keeps that absolute library path.
- Debian/Ubuntu: `sudo apt install libssl-dev pkg-config` (found automatically).
- Fedora: `sudo dnf install openssl-devel pkgconf`.

Check: `openssl version` should say 3.x, and on macOS
`otool -L target/release/nfse | grep ssl` should point into `$OPENSSL_DIR/lib`.

### OpenSC (run time)

The token is used through OpenSC's PKCS#11 module, `opensc-pkcs11.so`, loaded
when the program runs (nothing is linked at build time).

- Packaged: `brew install opensc` (macOS) or `sudo apt install opensc pcscd`
    (Debian/Ubuntu; `pcscd` must be running).
- From a fork or a source checkout (e.g. a branch with card fixes):

    ```bash
    ./bootstrap && ./configure --prefix=/usr/local && make && sudo make install
    ```

    which installs `/usr/local/lib/opensc-pkcs11.so`. Install it to a private
    prefix instead (`--prefix=$HOME/opt/opensc`, no `sudo`) to keep it apart
    from a packaged OpenSC.

The module is looked up in the default paths listed under
[Environment](#environment), in that order. When it lives elsewhere, or both a
packaged and a source build are installed, point to it explicitly:

```bash
export NFSE_PKCS11_MODULE="$HOME/opt/opensc/lib/opensc-pkcs11.so"
```

Check that the card is seen and that the module is the one you expect:

```bash
pkcs11-tool --module "$NFSE_PKCS11_MODULE" -L   # slots and token label
pkcs11-tool --module "$NFSE_PKCS11_MODULE" -O   # certificates and keys (CKA_ID)
```

## Parameters

- `--staging` - uses the staging ("produção restrita") server. Enabled by default.
- `--production` - uses the production server, creating a real NFS.
- `--dry-run` - prints out the generated DPS, unsigned, and quits. The token is
    not used.
- `--submit` - actually submits the DPS and prints out the created NFS's XML.
    Without it, the signed DPS is printed.
- `--reuse nfs.xml` - reads `nfs.xml` (an NFS-e, or a DPS) and reuses its data
    (except for the DPS id). Its fields can be overridden by the input JSON.
- `--today` - sets the NFS date (`dCompet`) to today (overrides `--reuse` and
    the input file).
- `--xml-outfile` - saves the XML to a file instead of `stdout`. The file name
    is the DPS id.
- `--pdf-outfile` - saves the DANFSe PDF to a file (needs `--submit`). The file
    name is the DPS id.
- `--cnpj 12345678000195` - refuses a certificate that is not this CNPJ's.
- `--list-certificates` - lists the certificates that can sign now (in date,
    not a CA, with the right key usages) with their key ids, and quits.
    `--all` also lists the others. Pick one with `NFSE_KEY_ID`.
- `--lookup <DPS id>` - prints the access key of the NFS-e issued for a DPS,
    and quits; exits with 1 when there is none.
- `--help` - prints this parameters list.

Exit codes: 1 failure or nothing found by `--lookup`, 2 bad input, 3 token,
PIN or certificate, 4 rejected by the RFB (the reasons are listed), 5 outcome
unknown, 6 network.

## Input

The input JSON is read from `stdin` and mirrors the `infDPS` element of the DPS
(layout 1.01): keys are the XSD element names, nested as in the XML. Order does
not matter; the XML is written in schema order. See
[`examples/input.json`](examples/input.json) for the export-of-services case.

- Every element the XSD requires must be present, unless `--reuse` provides it.
    All missing or unknown fields are reported at once.
- Decimal values may be numbers or strings (`1000` becomes `1000.00`). Codes
    with leading zeros (`"010101"`, `"01"`) must be strings.
- `null` removes a field taken from `--reuse`. Setting one option of a choice
    (e.g. `pTotTrib` instead of `vTotTrib`) replaces the other.
- `tpEmit` defaults to `1` (prestador).
- Fields that moved between the production and staging layouts (`finNFSe`,
    `indDest`, `dest`, `CST`, `cClassTrib`, `vServMoeda`/`vFatura`) are moved
    automatically, so an NFS-e from either
    environment can be reused in the other.
- The BRL value (`valores.vServPrest.vServ`) is always provided by you; it is not
    computed from the exchange rate.

### Export of services in staging (NT 009)

Staging applies the NT 009 rules (Anexo I of 2026-11-24). An export to a foreign
taker went through (cStat 100) with these overrides on top of a production NFS-e:

```json
{"prest": {"IM": "<IM as registered in staging>"},
 "IBSCBS": {"cIndOp": null,
            "valores": {"trib": {"CST": "410", "cClassTrib": "410004"}}}}
```

- `410004` (exports, LC 214 art. 8) is not taxed for IBS/CBS, so `cIndOp` and
    `gIBSCBS` are forbidden (E0859, E0961), and the taker needs no CPF/CNPJ
    or Brazilian address (E0243, E0239 apply to taxed operations only).
- With a taxed code (`000001`), `cIndOp` is required (E0860) and, with
    `indDest = 0`, E0243 rejects a foreign taker.
- The production layout of 2026-02-09 still requires `cIndOp`, so the example
    keeps the production form.
- Staging keeps its own CNC: the IM may differ from production (E0116).

Generated by the tool, and rejected in the input: `tpAmb`, `dhEmi` (now,
Brasília time), `verAplic`, `serie` (the year, `YYYY`) and `nDPS` (`MMDDHHmmSS`,
written without leading zeros as the schema requires). The DPS id is built from
them and never reused.

## Environment

| Variable | Use |
|---|---|
| `NFSE_PKCS11_MODULE` | PKCS#11 module. Default: the first that exists of `/opt/homebrew/lib`, `/usr/local/lib`, `/Library/OpenSC/lib` (macOS) or `/usr/lib/x86_64-linux-gnu`, `/usr/lib/aarch64-linux-gnu`, `/usr/lib64`, `/usr/lib`, `/usr/local/lib` (Linux), each with `opensc-pkcs11.so` |
| `NFSE_PIN` | Token PIN. Default: asked on the terminal |
| `NFSE_TOKEN_LABEL` | Token to use when more than one shows a certificate |
| `NFSE_KEY_ID` | Key id (hex) to use, from `--list-certificates` |
| `NFSE_KEY_LABEL` | Label of the key to use |
| `NFSE_CA_BUNDLE` | PEM file with extra trusted roots, added to OpenSSL's default store |
| `NFSE_SEFIN_URL`, `NFSE_ADN_URL` | Base URL overrides (tests, municipal hosts) |
| `NFSE_RECOVERY_DELAYS_MS` | Comma-separated waits before each lookup after an uncertain submission |

## How it works

`src/cli.rs` reads the environment, `--reuse` and the input, builds the DPS
with `nfse::dps`, opens the token with `nfse::session::Session` (which checks
`--cnpj`), signs, and submits through the session's RFB client. Everything
about the DPS layout, the token and mutual TLS lives in libnfse; see its
README.

If a submission's outcome is unknown (timeout, 5xx), the tool looks the DPS id
up instead of submitting a new DPS, and resends the same signed bytes at most
once. If it still cannot tell, it saves `<DPS id>-signed.xml`, exits with 5 and
says to run `nfse --lookup <DPS id>` before trying again.

## Tests

```bash
$ make test   # cargo test, clippy and rustfmt
```

The token and end-to-end tests use SoftHSM, OpenSC's `pkcs11-tool` and
`openssl`, and are skipped when those are missing (`apt install softhsm2
opensc` or `brew install softhsm opensc`). `libsofthsm2.so` is looked up in
`/usr/lib/softhsm/` and the Homebrew prefixes; set `SOFTHSM_MODULE` to use
another path.

Test fixtures are synthetic. Do not add real NFS-e XMLs to the repository.

## Troubleshooting TLS

```bash
$ RUST_LOG=nfse=info nfse --reuse last.xml --submit
```

logs `signing the TLS handshake on the token` when the server asks for the
client certificate and the token signs it.

## License

GPL-3.0-only. See `LICENSE`.
