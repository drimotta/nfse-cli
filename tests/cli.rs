// SPDX-License-Identifier: GPL-3.0-only
//! The nfse binary end to end: a SoftHSM token, and a local HTTPS server
//! standing in for Sefin and ADN.

use nfse_testkit::*;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;

static LOCK: Mutex<()> = Mutex::new(());

const INPUT: &str = include_str!("../examples/input.json");
const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/nfse-ibscbs.xml"
);

struct Run<'a> {
    token: Option<&'a TestToken>,
    base: Option<&'a str>,
    env: Vec<(&'a str, &'a str)>,
}

impl<'a> Run<'a> {
    fn offline() -> Run<'a> {
        Run {
            token: None,
            base: None,
            env: Vec::new(),
        }
    }

    fn token(t: &'a TestToken) -> Run<'a> {
        Run {
            token: Some(t),
            base: None,
            env: Vec::new(),
        }
    }

    fn server(mut self, base: &'a str) -> Run<'a> {
        self.base = Some(base);
        self
    }

    fn env(mut self, k: &'a str, v: &'a str) -> Run<'a> {
        self.env.push((k, v));
        self
    }

    fn run(&self, args: &[&str], stdin: &str, cwd: &Path) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_nfse"));
        cmd.args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, _) in std::env::vars() {
            if k.starts_with("NFSE_") {
                cmd.env_remove(k);
            }
        }
        if let Some(t) = self.token {
            cmd.env("SOFTHSM2_CONF", t.path("softhsm2.conf"))
                .env("NFSE_PKCS11_MODULE", softhsm_module())
                .env("NFSE_PIN", PIN)
                .env("NFSE_CA_BUNDLE", t.path("ca.pem"));
        }
        if let Some(base) = self.base {
            cmd.env("NFSE_SEFIN_URL", format!("{base}/SefinNacional"))
                .env("NFSE_ADN_URL", base)
                .env("NFSE_RECOVERY_DELAYS_MS", "10");
        }
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn dps_id(stderr: &str) -> String {
    stderr
        .lines()
        .find_map(|l| l.strip_prefix("DPS id: "))
        .unwrap()
        .split(' ')
        .next()
        .unwrap()
        .to_string()
}

fn token_ready() -> Option<std::sync::MutexGuard<'static, ()>> {
    if !have(&["softhsm2-util", "pkcs11-tool", "openssl"]) {
        eprintln!("skipped: SoftHSM, OpenSC tools or openssl not installed");
        return None;
    }
    Some(LOCK.lock().unwrap_or_else(|e| e.into_inner()))
}

#[test]
fn dry_run_prints_the_unsigned_dps() {
    let dir = tempfile::tempdir().unwrap();
    let out = Run::offline().run(&["--dry-run"], INPUT, dir.path());
    assert!(out.status.success(), "{}", text(&out.stderr));
    let xml = text(&out.stdout);
    assert!(xml.contains("<tpAmb>2</tpAmb>"), "{xml}");
    assert!(!xml.contains("<Signature"));
    assert!(text(&out.stderr).contains("DPS id: DPS3106200212345678000195"));
}

#[test]
fn missing_fields_are_listed_and_exit_with_the_input_code() {
    let dir = tempfile::tempdir().unwrap();
    let out = Run::offline().run(&["--dry-run"], r#"{"dCompet":"2026-11-01"}"#, dir.path());
    assert_eq!(out.status.code(), Some(2));
    let err = text(&out.stderr);
    assert!(
        err.contains("prest: required") && err.contains("serv: required"),
        "{err}"
    );
}

#[test]
fn reuse_with_an_override() {
    let dir = tempfile::tempdir().unwrap();
    let out = Run::offline().run(
        &["--dry-run", "--reuse", FIXTURE],
        r#"{"valores":{"vServPrest":{"vServ":"1234.56"}}}"#,
        dir.path(),
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let xml = text(&out.stdout);
    assert!(
        xml.contains("<vServ>1234.56</vServ>") && xml.contains("<xNome>Example Corp</xNome>"),
        "{xml}"
    );
}

#[test]
fn lists_only_usable_certificates_unless_asked_for_all() {
    let Some(_g) = token_ready() else { return };
    let t = TestToken::new(false);
    t.add_self_signed("02", "EXPIRED LTDA:11111111000111", -90, -1);
    let dir = tempfile::tempdir().unwrap();
    let out = Run::token(&t).run(&["--list-certificates"], "", dir.path());
    let listed = text(&out.stdout);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        listed.contains("01  EMPRESA TESTE  CNPJ 12345678000195"),
        "{listed}"
    );
    assert!(!listed.contains("EXPIRED"), "{listed}");

    let out = Run::token(&t).run(&["--list-certificates", "--all"], "", dir.path());
    let listed = text(&out.stdout);
    assert!(
        listed.contains("EXPIRED LTDA") && listed.contains("not usable"),
        "{listed}"
    );
}

#[test]
fn refuses_a_certificate_of_another_cnpj() {
    let Some(_g) = token_ready() else { return };
    let t = TestToken::new(false);
    let dir = tempfile::tempdir().unwrap();
    let out = Run::token(&t).run(&["--cnpj", "99999999000199"], INPUT, dir.path());
    assert_eq!(out.status.code(), Some(3), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("99999999000199"));
    assert!(out.stdout.is_empty());
}

#[test]
fn a_wrong_pin_exits_with_the_token_code() {
    let Some(_g) = token_ready() else { return };
    let t = TestToken::new(false);
    let dir = tempfile::tempdir().unwrap();
    let out = Run::token(&t)
        .env("NFSE_PIN", "0000")
        .run(&[], INPUT, dir.path());
    assert_eq!(out.status.code(), Some(3));
    assert!(
        text(&out.stderr).contains("wrong PIN"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn signs_submits_and_saves_xml_and_pdf() {
    let Some(_g) = token_ready() else { return };
    let t = TestToken::new(false);
    let dir = tempfile::tempdir().unwrap();

    // Without --submit: the signed DPS.
    let out = Run::token(&t).env("NFSE_KEY_ID", "01").run(
        &["--cnpj", "12345678000195"],
        INPUT,
        dir.path(),
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("<SignatureValue>"));

    let (base, seen) = serve(
        &t,
        Box::new(|method, path, _| match (method, path) {
            ("POST", "/SefinNacional/nfse") => (
                201,
                "application/json".into(),
                format!(
                    r#"{{"chaveAcesso":"K9","nfseXmlGZipB64":"{}"}}"#,
                    nfse::connector::gzip_b64(b"<NFSe>issued</NFSe>")
                ),
            ),
            ("GET", "/danfse/K9") => (200, "application/pdf".into(), "%PDF-1.4 test".into()),
            _ => (404, "text/plain".into(), String::new()),
        }),
    );
    let out = Run::token(&t).server(&base).run(
        &["--submit", "--xml-outfile", "--pdf-outfile"],
        INPUT,
        dir.path(),
    );
    let err = text(&out.stderr);
    assert!(out.status.success(), "{err}");
    let id = dps_id(&err);
    assert_eq!(
        std::fs::read_to_string(dir.path().join(format!("{id}.xml"))).unwrap(),
        "<NFSe>issued</NFSe>"
    );
    assert_eq!(
        std::fs::read(dir.path().join(format!("{id}.pdf"))).unwrap(),
        b"%PDF-1.4 test"
    );
    assert_eq!(
        seen.lock().unwrap().requests,
        ["POST /SefinNacional/nfse", "GET /danfse/K9"]
    );
}

#[test]
fn a_rejection_lists_the_reasons() {
    let Some(_g) = token_ready() else { return };
    let t = TestToken::new(false);
    let dir = tempfile::tempdir().unwrap();
    let (base, _) = serve(
        &t,
        Box::new(|_, _, _| {
            (
                400,
                "application/json".into(),
                r#"{"erros":[{"codigo":"E0014","descricao":"duplicada"}]}"#.into(),
            )
        }),
    );
    let out = Run::token(&t)
        .server(&base)
        .run(&["--submit"], INPUT, dir.path());
    assert_eq!(out.status.code(), Some(4));
    assert!(
        text(&out.stderr).contains("E0014 - duplicada"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn an_unknown_outcome_saves_the_signed_dps_and_says_to_look_it_up() {
    let Some(_g) = token_ready() else { return };
    let t = TestToken::new(false);
    let dir = tempfile::tempdir().unwrap();
    let (base, _) = serve(
        &t,
        Box::new(|_, _, _| (503, "text/plain".into(), "down".into())),
    );
    let out = Run::token(&t)
        .server(&base)
        .run(&["--submit"], INPUT, dir.path());
    assert_eq!(out.status.code(), Some(5));
    let err = text(&out.stderr);
    let id = dps_id(&err);
    let saved = std::fs::read_to_string(dir.path().join(format!("{id}-signed.xml"))).unwrap();
    assert!(saved.contains("<SignatureValue>"));
    assert!(err.contains(&format!("nfse --lookup {id}")), "{err}");
}

#[test]
fn looks_a_dps_up() {
    let Some(_g) = token_ready() else { return };
    let t = TestToken::new(false);
    let dir = tempfile::tempdir().unwrap();
    let (base, _) = serve(
        &t,
        Box::new(|_, path, _| match path {
            "/SefinNacional/dps/DPS9" => (
                200,
                "application/json".into(),
                r#"{"chaveAcesso":"K9"}"#.into(),
            ),
            _ => (404, "text/plain".into(), String::new()),
        }),
    );
    let out = Run::token(&t)
        .server(&base)
        .run(&["--lookup", "DPS9"], "", dir.path());
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout).trim(), "K9");

    let out = Run::token(&t)
        .server(&base)
        .run(&["--lookup", "DPS8"], "", dir.path());
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("no NFS-e for DPS8"),
        "{}",
        text(&out.stderr)
    );
}
