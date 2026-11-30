// SPDX-License-Identifier: GPL-3.0-only
//! Command line: build the DPS from the input, sign it on the token and,
//! with `--submit`, send it and output the NFS-e.
#![forbid(unsafe_code)]

use chrono::{DateTime, FixedOffset, Utc};
use clap::Parser;
use nfse::dps::{self, Dps, brt};
use nfse::session::{self, Client, ClientOptions, Selection, Session};
use nfse::{Environment, Error, Result, input, pkcs11};
use serde_json::{Map, Value};
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Issues an NFS-e through the Emissor Nacional: reads the input JSON from
/// stdin, builds the DPS, signs it with the A3 token (OpenSC) and, with
/// --submit, sends it to the RFB.
#[derive(Parser, Debug)]
#[command(name = "nfse", version, after_help = AFTER_HELP)]
pub struct Args {
    /// Use the staging ("produção restrita") server. The default.
    #[arg(long, conflicts_with = "production")]
    pub staging: bool,
    /// Use the production server, creating a real NFS-e.
    #[arg(long)]
    pub production: bool,
    /// Print the unsigned DPS and quit, without using the token.
    #[arg(long, conflicts_with_all = ["submit", "pdf_outfile"])]
    pub dry_run: bool,
    /// Submit the signed DPS and print the NFS-e XML.
    #[arg(long)]
    pub submit: bool,
    /// Refuse a certificate that is not this CNPJ's.
    #[arg(long, value_name = "CNPJ")]
    pub cnpj: Option<String>,
    /// Reuse the data of an earlier NFS-e (or DPS) XML, except the DPS id. The
    /// input JSON overrides its fields.
    #[arg(long, value_name = "NFS.XML")]
    pub reuse: Option<PathBuf>,
    /// Set the competência date (dCompet) to today, over --reuse and the input.
    #[arg(long)]
    pub today: bool,
    /// Save the XML to <DPS id>.xml instead of printing it.
    #[arg(long)]
    pub xml_outfile: bool,
    /// Save the DANFSe PDF to <DPS id>.pdf (needs --submit).
    #[arg(long, requires = "submit")]
    pub pdf_outfile: bool,
    /// List the certificates that can sign now, with their key ids, and quit.
    #[arg(long, conflicts_with_all = ["submit", "dry_run", "lookup"])]
    pub list_certificates: bool,
    /// With --list-certificates: also those that cannot sign.
    #[arg(long, requires = "list_certificates")]
    pub all: bool,
    /// Print the access key of the NFS-e issued for a DPS id, and quit.
    #[arg(long, value_name = "DPS_ID", conflicts_with_all = ["submit", "dry_run"])]
    pub lookup: Option<String>,
}

const AFTER_HELP: &str = "Environment:
  NFSE_PKCS11_MODULE       PKCS#11 module (default: the first OpenSC module found)
  NFSE_PIN                 token PIN (default: asked on the terminal)
  NFSE_TOKEN_LABEL         token to use when there is more than one
  NFSE_KEY_ID              key id (hex) from --list-certificates
  NFSE_KEY_LABEL           label of the key, when the token has more than one
  NFSE_CA_BUNDLE           PEM file with extra trusted roots (ICP-Brasil)
  NFSE_SEFIN_URL           Sefin Nacional base URL override
  NFSE_ADN_URL             ADN base URL override
  NFSE_RECOVERY_DELAYS_MS  waits before each lookup after an uncertain submission

Exit codes: 1 failure or nothing found by --lookup, 2 bad input, 3 token, PIN or certificate, 4 rejected
by the RFB, 5 outcome unknown (look the DPS up first), 6 network.";

impl Args {
    pub fn environment(&self) -> Environment {
        if self.production {
            Environment::Production
        } else {
            Environment::Staging
        }
    }
}

/// The exit code for an error, as listed in the help.
pub fn exit_code(e: &Error) -> i32 {
    match e {
        Error::Input(_) => 2,
        Error::Token(_) | Error::Pin | Error::PinLocked | Error::CertificateMismatch { .. } => 3,
        Error::Rejected(_) => 4,
        Error::UnknownOutcome { .. } => 5,
        Error::Network(_) => 6,
        Error::Internal(_) => 1,
    }
}

/// Settings read from the environment.
#[derive(Debug, Default, Clone)]
pub struct Settings {
    pub module: Option<String>,
    pub pin: Option<String>,
    pub selection: Selection,
    pub ca_bundle: Option<PathBuf>,
    pub sefin_url: Option<String>,
    pub adn_url: Option<String>,
    pub recovery_delays: Option<Vec<Duration>>,
}

impl Settings {
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Result<Settings> {
        let get = |k: &str| get(k).filter(|v| !v.is_empty());
        let recovery_delays = match get("NFSE_RECOVERY_DELAYS_MS") {
            Some(list) => Some(
                list.split(',')
                    .map(|ms| ms.trim().parse().map(Duration::from_millis))
                    .collect::<std::result::Result<_, _>>()
                    .map_err(|e| Error::Input(format!("NFSE_RECOVERY_DELAYS_MS: {e}")))?,
            ),
            None => None,
        };
        Ok(Settings {
            module: get("NFSE_PKCS11_MODULE"),
            pin: get("NFSE_PIN"),
            selection: Selection {
                token_label: get("NFSE_TOKEN_LABEL"),
                key_label: get("NFSE_KEY_LABEL"),
                key_id: get("NFSE_KEY_ID"),
                cnpj: None,
            },
            ca_bundle: get("NFSE_CA_BUNDLE").map(PathBuf::from),
            sefin_url: get("NFSE_SEFIN_URL"),
            adn_url: get("NFSE_ADN_URL"),
            recovery_delays,
        })
    }

    fn module(&self) -> Result<PathBuf> {
        pkcs11::resolve_module(self.module.as_deref(), std::env::consts::OS, Path::exists)
    }

    pub fn client_options(&self, env: Environment) -> ClientOptions {
        ClientOptions {
            environment: env,
            sefin_url: self.sefin_url.clone(),
            adn_url: self.adn_url.clone(),
            ca_bundle: self.ca_bundle.clone(),
            recovery_delays: self.recovery_delays.clone(),
        }
    }
}

/// The DPS content from `--reuse`, the input JSON and `--today`.
pub fn content(args: &Args, stdin: &str, now: DateTime<FixedOffset>) -> Result<Map<String, Value>> {
    let reused = match &args.reuse {
        Some(path) => {
            let xml = std::fs::read_to_string(path)
                .map_err(|e| Error::Input(format!("cannot read {}: {e}", path.display())))?;
            Some(
                input::infdps_from_xml(&xml)
                    .map_err(|e| e.context(format!("cannot reuse {}", path.display())))?,
            )
        }
        None => None,
    };
    let mut overrides = input::parse_json(stdin)?;
    if args.today {
        let today = now.with_timezone(&brt()).format("%Y-%m-%d").to_string();
        overrides.insert("dCompet".into(), Value::String(today));
    }
    input::combine(reused, &overrides, args.environment())
}

fn read_stdin() -> Result<String> {
    let mut stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Ok(String::new());
    }
    let mut text = String::new();
    stdin
        .read_to_string(&mut text)
        .map_err(|e| Error::Input(format!("cannot read stdin: {e}")))?;
    Ok(text)
}

fn open_session(settings: &Settings, cnpj: Option<&str>) -> Result<Session> {
    let pin = match &settings.pin {
        Some(pin) => pin.clone(),
        None => rpassword::prompt_password("Token PIN: ")
            .map_err(|e| Error::Token(format!("cannot read the PIN: {e}")))?,
    };
    let selection = Selection {
        cnpj: cnpj.map(str::to_string),
        ..settings.selection.clone()
    };
    Session::open(&settings.module()?, &selection, &pin)
}

/// One line per certificate: key id, holder, document, validity, token.
pub fn certificate_line(c: &session::Certificate, now: DateTime<Utc>) -> String {
    let Some(info) = &c.info else {
        return format!("{}  (unreadable certificate)  [{}]", c.id, c.token_label);
    };
    let document = match (&info.cnpj, &info.cpf) {
        (Some(cnpj), _) => format!("CNPJ {cnpj}"),
        (None, Some(cpf)) => format!("CPF {cpf}"),
        (None, None) => "no document".into(),
    };
    let mut line = format!(
        "{}  {}  {}  valid until {}  [{}]",
        c.id,
        info.holder,
        document,
        info.not_after.format("%Y-%m-%d"),
        c.token_label
    );
    if !info.usable(now) {
        line.push_str("  (not usable)");
    }
    line
}

fn list_certificates(settings: &Settings, all: bool, out: &mut dyn Write) -> Result<()> {
    let module = settings.module()?;
    let now = Utc::now();
    let certificates = if all {
        session::list_certificates(&module)?
    } else {
        session::usable_certificates(&module, now)?
    };
    if certificates.is_empty() {
        eprintln!("no usable certificate found; --all lists every one");
    }
    for c in &certificates {
        writeln!(out, "{}", certificate_line(c, now))?;
    }
    Ok(())
}

/// Writes `data` to `<id>.<ext>` or to stdout.
fn output(out: &mut dyn Write, to_file: bool, id: &str, ext: &str, data: &[u8]) -> Result<()> {
    if to_file {
        let path = format!("{id}.{ext}");
        std::fs::write(&path, data)?;
        eprintln!("saved {path}");
    } else {
        out.write_all(data)?;
        out.write_all(b"\n")?;
    }
    Ok(())
}

fn submit(
    args: &Args,
    client: &Client,
    dps: &Dps,
    signed: &str,
    out: &mut dyn Write,
) -> Result<()> {
    let issued = match client.submit(signed, &dps.id) {
        Err(Error::UnknownOutcome { dps_id, message }) => {
            let path = format!("{dps_id}-signed.xml");
            std::fs::write(&path, signed)?;
            let environment = if args.production { " --production" } else { "" };
            return Err(Error::UnknownOutcome {
                message: format!(
                    "{message}\nThe signed DPS was saved to {path}. Check with \
                     `nfse --lookup {dps_id}{environment}` before submitting again, \
                     and never submit it with a new DPS id."
                ),
                dps_id,
            });
        }
        other => other?,
    };
    eprintln!("NFS-e issued: {}", issued.chave_acesso);
    output(
        out,
        args.xml_outfile,
        &dps.id,
        "xml",
        issued.nfse_xml.as_bytes(),
    )?;
    if args.pdf_outfile {
        let pdf = client.fetch_danfe(&issued.chave_acesso).map_err(|e| {
            e.context("the NFS-e was issued, but its DANFSe PDF could not be fetched")
        })?;
        output(out, true, &dps.id, "pdf", &pdf)?;
    }
    Ok(())
}

/// The exit code of a lookup that finds nothing.
const NOT_FOUND: i32 = 1;

/// Runs the command and returns the exit code; errors map to theirs through
/// [`exit_code`].
pub fn main() -> Result<i32> {
    let args = Args::parse();
    let settings = Settings::from_env(|k| std::env::var(k).ok())?;
    let env = args.environment();
    let mut stdout = std::io::stdout().lock();
    if args.list_certificates {
        return list_certificates(&settings, args.all, &mut stdout).map(|()| 0);
    }
    if let Some(dps_id) = &args.lookup {
        let s = open_session(&settings, args.cnpj.as_deref())?;
        return match s.client(&settings.client_options(env))?.lookup(dps_id)? {
            Some(chave) => {
                writeln!(stdout, "{chave}")?;
                Ok(0)
            }
            None => {
                eprintln!("no NFS-e for {dps_id}");
                Ok(NOT_FOUND)
            }
        };
    }

    let now = Utc::now().with_timezone(&brt());
    let dps = dps::build_dps(&content(&args, &read_stdin()?, now)?, env, now)?;
    let env_name = match env {
        Environment::Production => "production",
        Environment::Staging => "staging",
    };
    eprintln!("DPS id: {} ({env_name})", dps.id);
    let unsigned = dps.xml();
    if args.dry_run {
        return output(
            &mut stdout,
            args.xml_outfile,
            &dps.id,
            "xml",
            unsigned.as_bytes(),
        )
        .map(|()| 0);
    }
    let s = open_session(&settings, args.cnpj.as_deref())?;
    let signed = s.sign_dps(&unsigned)?;
    if !args.submit {
        return output(
            &mut stdout,
            args.xml_outfile,
            &dps.id,
            "xml",
            signed.xml.as_bytes(),
        )
        .map(|()| 0);
    }
    let client = s.client(&settings.client_options(env))?;
    submit(&args, &client, &dps, &signed.xml, &mut stdout).map(|()| 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn args(list: &[&str]) -> Args {
        Args::try_parse_from(std::iter::once("nfse").chain(list.iter().copied())).unwrap()
    }

    fn now() -> DateTime<FixedOffset> {
        brt().with_ymd_and_hms(2026, 12, 3, 9, 0, 0).unwrap()
    }

    const FIXTURE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/nfse-ibscbs.xml"
    );

    #[test]
    fn staging_is_the_default() {
        assert_eq!(args(&[]).environment(), Environment::Staging);
        assert_eq!(
            args(&["--production"]).environment(),
            Environment::Production
        );
        assert!(Args::try_parse_from(["nfse", "--staging", "--production"]).is_err());
    }

    #[test]
    fn flag_combinations() {
        assert!(Args::try_parse_from(["nfse", "--dry-run", "--submit"]).is_err());
        assert!(Args::try_parse_from(["nfse", "--pdf-outfile"]).is_err());
        assert!(Args::try_parse_from(["nfse", "--all"]).is_err());
        assert!(Args::try_parse_from(["nfse", "--list-certificates", "--submit"]).is_err());
        assert!(Args::try_parse_from(["nfse", "--lookup", "DPS1", "--submit"]).is_err());
        assert!(
            Args::try_parse_from(["nfse", "--submit", "--pdf-outfile", "--xml-outfile"]).is_ok()
        );
    }

    #[test]
    fn settings_from_env() {
        let s = Settings::from_env(|k| match k {
            "NFSE_PIN" => Some("1".into()),
            "NFSE_SEFIN_URL" => Some("https://localhost:1/S".into()),
            "NFSE_KEY_LABEL" => Some(String::new()),
            "NFSE_RECOVERY_DELAYS_MS" => Some("10, 20".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(s.pin.as_deref(), Some("1"));
        assert_eq!(s.selection.key_label, None);
        let o = s.client_options(Environment::Production);
        assert_eq!(o.sefin_url.as_deref(), Some("https://localhost:1/S"));
        assert_eq!(o.adn_url, None);
        assert_eq!(
            o.recovery_delays,
            Some(vec![Duration::from_millis(10), Duration::from_millis(20)])
        );
        let bad = Settings::from_env(|k| (k == "NFSE_RECOVERY_DELAYS_MS").then(|| "soon".into()));
        assert!(matches!(bad, Err(Error::Input(_))));
    }

    #[test]
    fn exit_codes_follow_what_to_do() {
        assert_eq!(exit_code(&Error::Input("x".into())), 2);
        assert_eq!(exit_code(&Error::Pin), 3);
        let mismatch = Error::CertificateMismatch {
            expected: "1".into(),
            found: None,
        };
        assert_eq!(exit_code(&mismatch), 3);
        assert_eq!(exit_code(&Error::Rejected(vec![])), 4);
        let unknown = Error::UnknownOutcome {
            dps_id: "D".into(),
            message: "m".into(),
        };
        assert_eq!(exit_code(&unknown), 5);
        assert_eq!(exit_code(&Error::Network("x".into())), 6);
    }

    #[test]
    fn today_overrides_reuse_and_input() {
        let a = args(&["--reuse", FIXTURE, "--today"]);
        let c = content(&a, r#"{"dCompet":"2020-01-01"}"#, now()).unwrap();
        assert_eq!(c["dCompet"], "2026-12-03");
    }

    #[test]
    fn reuse_keeps_fields_and_input_overrides_them() {
        let input = r#"{"serv":{"comExt":{"vServMoeda":6000}}}"#;
        let staging = content(&args(&["--reuse", FIXTURE]), input, now()).unwrap();
        assert_eq!(staging["dCompet"], "2026-10-01");
        // Staging (the default) has vFatura where production has vServMoeda.
        assert_eq!(staging["serv"]["comExt"]["vFatura"], 6000);
        assert_eq!(staging["serv"]["comExt"]["tpMoeda"], "840");
        let production =
            content(&args(&["--reuse", FIXTURE, "--production"]), input, now()).unwrap();
        assert_eq!(production["serv"]["comExt"]["vServMoeda"], 6000);
    }

    #[test]
    fn missing_fields_fail_without_reuse() {
        let err = content(&args(&[]), "{}", now()).unwrap_err();
        assert!(
            matches!(&err, Error::Input(m) if m.contains("prest: required")),
            "{err}"
        );
    }

    #[test]
    fn a_missing_reuse_file_is_an_input_error() {
        let err = content(&args(&["--reuse", "/nonexistent.xml"]), "{}", now()).unwrap_err();
        assert!(matches!(err, Error::Input(_)));
    }
}
