//! Storage Mocambo via WebDAV (#57): servidor HTTP local de teste que
//! reproduz a semântica verificada do Mocambo real (dav-server 0.11 sobre
//! LocalFs): GET/HEAD/PUT em `/dav`, ETag nas respostas, `If-Match` /
//! `If-None-Match` avaliados no PUT com 412, 401 sem token válido, 404 para
//! ausente. O comportamento do servidor real é verificado ao vivo à parte
//! (laudo na spec #57); aqui o storage é provado contra a mesma semântica.
#![cfg(feature = "storage-mocambo")]

use mandu_core::config::ManduConfig;
use mandu_core::mocambo::MocamboStorage;
use mandu_core::shell::{EditorShell, SaveOutcome, Storage};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

const TOKEN: &str = "token-de-teste";

#[derive(Clone)]
struct StoredFile {
    bytes: Vec<u8>,
    etag: String,
}

#[derive(Default)]
struct DavState {
    files: HashMap<String, StoredFile>,
    next_etag: u64,
    requests: Vec<String>,
    request_details: Vec<String>,
}

struct TestDav {
    base_url: String,
    state: Arc<Mutex<DavState>>,
}

impl TestDav {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind do servidor de teste");
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(DavState::default()));
        let server_state = Arc::clone(&state);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let state = Arc::clone(&server_state);
                thread::spawn(move || handle(stream, &state));
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            state,
        }
    }

    fn storage(&self, root: &str) -> MocamboStorage {
        MocamboStorage::new(&self.base_url, root, TOKEN).expect("storage de teste")
    }

    /// Escrita externa direta no servidor, como outro cliente faria.
    fn external_write(&self, dav_path: &str, bytes: &[u8]) {
        let mut state = self.state.lock().unwrap();
        state.next_etag += 1;
        let etag = format!("\"externo-{}\"", state.next_etag);
        state.files.insert(
            dav_path.to_string(),
            StoredFile {
                bytes: bytes.to_vec(),
                etag,
            },
        );
    }

    fn stored(&self, dav_path: &str) -> Option<Vec<u8>> {
        self.state
            .lock()
            .unwrap()
            .files
            .get(dav_path)
            .map(|f| f.bytes.clone())
    }

    fn requests(&self) -> Vec<String> {
        self.state.lock().unwrap().requests.clone()
    }

    /// Linha de requisição + cabeçalhos relevantes (Authorization,
    /// User-Agent) de cada requisição recebida, na ordem.
    fn request_details(&self) -> Vec<String> {
        self.state.lock().unwrap().request_details.clone()
    }
}

fn handle(mut stream: TcpStream, state: &Arc<Mutex<DavState>>) {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end;
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = find(&buf, b"\r\n\r\n") {
                    header_end = pos + 4;
                    break;
                }
            }
            Err(_) => return,
        }
    }
    let headers_text = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = headers_text.lines();
    let request_line = lines.next().unwrap_or_default().to_string();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let raw_path = parts.next().unwrap_or_default().to_string();
    let mut headers: HashMap<String, String> = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let content_length: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_length {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    body.truncate(content_length);

    let mut state = state.lock().unwrap();
    state.requests.push(format!("{method} {raw_path}"));
    state.request_details.push(format!(
        "{method} {raw_path} authorization={} user-agent={}",
        headers.get("authorization").map_or("-", String::as_str),
        headers.get("user-agent").map_or("-", String::as_str),
    ));
    let authorized = headers
        .get("authorization")
        .is_some_and(|v| v == &format!("Bearer {TOKEN}"));
    if !authorized {
        respond(&mut stream, 401, "Unauthorized", None, b"sem token");
        return;
    }
    let path = percent_decode(&raw_path);
    match method.as_str() {
        "GET" | "HEAD" => match state.files.get(&path) {
            Some(file) => {
                let etag = file.etag.clone();
                let bytes = if method == "GET" {
                    file.bytes.clone()
                } else {
                    Vec::new()
                };
                respond(&mut stream, 200, "OK", Some(&etag), &bytes);
            }
            None => respond(&mut stream, 404, "Not Found", None, b"ausente"),
        },
        "PUT" => {
            let current = state.files.get(&path).map(|f| f.etag.clone());
            if let Some(if_match) = headers.get("if-match") {
                if current.as_deref() != Some(if_match.as_str()) {
                    respond(&mut stream, 412, "Precondition Failed", None, b"mudou");
                    return;
                }
            }
            if let Some(if_none) = headers.get("if-none-match") {
                if if_none == "*" && current.is_some() {
                    respond(&mut stream, 412, "Precondition Failed", None, b"existe");
                    return;
                }
            }
            state.next_etag += 1;
            let etag = format!("\"etag-{}\"", state.next_etag);
            let created = current.is_none();
            state.files.insert(
                path,
                StoredFile {
                    bytes: body,
                    etag: etag.clone(),
                },
            );
            if created {
                respond(&mut stream, 201, "Created", Some(&etag), b"");
            } else {
                respond(&mut stream, 204, "No Content", Some(&etag), b"");
            }
        }
        "PROPFIND" => {
            // Convenção do dublê (#129): coleção sob o segmento
            // `raiz-quebrada` é um servidor quebrado — 500, erro que
            // não é transporte nem status nomeado (401/404).
            if path.contains("raiz-quebrada") {
                respond(&mut stream, 500, "Internal Server Error", None, b"quebrado");
                return;
            }
            // Convenção do dublê (#129): coleção sob o segmento
            // `raiz-ausente` não existe — 404 como o servidor real faz
            // com uma raiz configurada errada.
            if path.contains("raiz-ausente") {
                respond(&mut stream, 404, "Not Found", None, b"ausente");
                return;
            }
            // 207 multistatus gerado dos arquivos gravados (#132): a
            // coleção, os filhos diretos (arquivo ou subdiretório) e os
            // netos entram no XML; o parse do storage filtra os netos.
            let prefix = format!("{path}/");
            let mut hrefs: Vec<String> = Vec::new();
            let mut dirs: Vec<String> = Vec::new();
            for key in state.files.keys() {
                let Some(rest) = key.strip_prefix(&prefix) else {
                    continue;
                };
                if let Some((dir, _)) = rest.split_once('/') {
                    let dir_href = format!("{prefix}{dir}/");
                    if !dirs.contains(&dir_href) {
                        dirs.push(dir_href);
                    }
                } else {
                    hrefs.push(key.clone());
                }
            }
            if hrefs.is_empty() && dirs.is_empty() {
                // Sem filhos gravados: o segmento `nada` é o marcador de
                // coleção inexistente da suíte do #132 (404); qualquer
                // outra coleção existe e está vazia — o servidor real
                // responde 207 só com a própria coleção, que é o que a
                // prova de conexão do #129 espera da raiz.
                if path.rsplit('/').next() == Some("nada") {
                    respond(&mut stream, 404, "Not Found", None, b"ausente");
                    return;
                }
                let xml = format!(
                    r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:"><D:response><D:href>{prefix}</D:href></D:response></D:multistatus>"#
                );
                respond(&mut stream, 207, "Multi-Status", None, xml.as_bytes());
                return;
            }
            hrefs.extend(dirs);
            hrefs.sort();
            let mut xml = String::from(
                r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:">"#,
            );
            xml.push_str(&format!(
                "<D:response><D:href>{prefix}</D:href></D:response>"
            ));
            for href in hrefs {
                xml.push_str(&format!("<D:response><D:href>{href}</D:href></D:response>"));
            }
            xml.push_str("</D:multistatus>");
            respond(&mut stream, 207, "Multi-Status", None, xml.as_bytes());
        }
        _ => respond(&mut stream, 405, "Method Not Allowed", None, b""),
    }
}

fn respond(stream: &mut TcpStream, status: u16, reason: &str, etag: Option<&str>, body: &[u8]) {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(etag) = etag {
        head.push_str(&format!("ETag: {etag}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let decoded = if bytes[i] == b'%' && i + 2 < bytes.len() {
            std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        } else {
            None
        };
        if let Some(byte) = decoded {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[test]
fn escreve_le_e_confere_existencia_na_raiz_configurada() {
    let dav = TestDav::start();
    let storage = dav.storage("Drive/Notas");

    assert!(!storage.exists(Path::new("nota.md")));
    let erro = storage.read(Path::new("nota.md")).unwrap_err();
    assert_eq!(erro.kind(), io::ErrorKind::NotFound);

    storage
        .write(Path::new("nota.md"), b"# Ola\n")
        .expect("PUT de arquivo novo");
    assert!(storage.exists(Path::new("nota.md")));
    assert_eq!(storage.read(Path::new("nota.md")).unwrap(), b"# Ola\n");
    assert_eq!(
        dav.stored("/dav/Drive/Notas/nota.md").unwrap(),
        b"# Ola\n",
        "caminho relativo resolve sob /dav/<root>"
    );

    storage
        .write(Path::new("nota.md"), b"# Ola de novo\n")
        .expect("PUT sobrescrevendo com ETag conhecido");
    assert_eq!(
        storage.read(Path::new("nota.md")).unwrap(),
        b"# Ola de novo\n"
    );
}

#[test]
fn listagem_propfind_atravessa_o_duble_e_lista_filhos_diretos() {
    // #132: o PROPFIND tem que atravessar o transporte e voltar com os
    // filhos diretos do diretório — arquivo e subdiretório, sem netos
    // e sem a própria coleção.
    let dav = TestDav::start();
    let storage = dav
        .storage("Drive/Notas")
        .with_install_name(Some("mandu-tablet".to_string()));
    storage.write(Path::new("refs/silva2024.md"), b"a").unwrap();
    storage.write(Path::new("refs/braga2023.md"), b"b").unwrap();
    storage.write(Path::new("refs/sub/fundo.md"), b"c").unwrap();

    let entries = storage.list(Path::new("refs")).expect("PROPFIND no dublê");
    assert_eq!(
        entries,
        vec![
            mandu_core::shell::ListEntry {
                path: Path::new("refs/braga2023.md").to_path_buf(),
                is_dir: false,
            },
            mandu_core::shell::ListEntry {
                path: Path::new("refs/silva2024.md").to_path_buf(),
                is_dir: false,
            },
            mandu_core::shell::ListEntry {
                path: Path::new("refs/sub").to_path_buf(),
                is_dir: true,
            },
        ]
    );

    let details = dav.request_details();
    let propfind: Vec<&String> = details
        .iter()
        .filter(|d| d.starts_with("PROPFIND "))
        .collect();
    assert_eq!(
        propfind.len(),
        1,
        "um PROPFIND chegou ao dublê: {details:?}"
    );
    assert!(
        propfind[0].contains(&format!("authorization=Bearer {TOKEN}")),
        "PROPFIND leva o Bearer: {}",
        propfind[0]
    );
    assert!(
        propfind[0].contains("user-agent=Mandu/") && propfind[0].contains("(mandu-tablet)"),
        "PROPFIND leva o User-Agent com install_name: {}",
        propfind[0]
    );
}

#[test]
fn listagem_com_token_errado_e_erro_de_permissao_nomeado() {
    // #132: 401 na listagem vira PermissionDenied, sem vazar o token.
    let dav = TestDav::start();
    let storage = MocamboStorage::new(&dav.base_url, "", "token-errado-secreto").unwrap();
    let erro = storage.list(Path::new("refs")).unwrap_err();
    assert_eq!(erro.kind(), io::ErrorKind::PermissionDenied);
    assert!(!erro.to_string().contains("token-errado-secreto"), "{erro}");
}

#[test]
fn listagem_de_diretorio_ausente_e_nao_encontrado() {
    let dav = TestDav::start();
    let storage = dav.storage("");
    let erro = storage.list(Path::new("nada")).unwrap_err();
    assert_eq!(erro.kind(), io::ErrorKind::NotFound);
}

#[test]
fn nome_com_espaco_e_acento_e_codificado_na_url() {
    let dav = TestDav::start();
    let storage = dav.storage("");
    storage
        .write(Path::new("anotação da manhã.md"), "conteúdo".as_bytes())
        .expect("PUT com acento e espaço");
    assert_eq!(
        storage.read(Path::new("anotação da manhã.md")).unwrap(),
        "conteúdo".as_bytes()
    );
    let requests = dav.requests();
    assert!(
        requests.iter().all(|r| r
            .split_once(' ')
            .is_some_and(|(_, path)| !path.contains(' '))),
        "espaço do nome não pode vazar cru na linha de requisição: {requests:?}"
    );
    assert!(
        requests.iter().any(|r| r.contains("%20")),
        "espaço deve ir percent-encoded: {requests:?}"
    );
}

#[test]
fn caminho_absoluto_e_parent_dir_sao_recusados() {
    let dav = TestDav::start();
    let storage = dav.storage("Drive");
    for path in ["/etc/passwd", "../fora.md", "sub/../../fora.md"] {
        let erro = storage.write(Path::new(path), b"x").unwrap_err();
        assert_eq!(erro.kind(), io::ErrorKind::InvalidInput, "path {path}");
        let erro = storage.read(Path::new(path)).unwrap_err();
        assert_eq!(erro.kind(), io::ErrorKind::InvalidInput, "path {path}");
    }
    assert!(dav.requests().is_empty(), "recusa é local, sem rede");
}

#[test]
fn token_errado_e_erro_de_autenticacao_claro_sem_vazar_segredo() {
    let dav = TestDav::start();
    let storage = MocamboStorage::new(&dav.base_url, "", "token-errado-secreto").unwrap();
    let erro = storage.read(Path::new("nota.md")).unwrap_err();
    assert_eq!(erro.kind(), io::ErrorKind::PermissionDenied);
    assert!(
        !erro.to_string().contains("token-errado-secreto"),
        "erro não pode conter o token: {erro}"
    );
    assert!(
        !format!("{storage:?}").contains("token-errado-secreto"),
        "Debug não pode conter o token"
    );
}

#[test]
fn servidor_fora_do_ar_e_erro_claro_nao_salvamento() {
    // Porta fechada: offline tem que falhar com causa, nunca fingir salvo.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let storage = MocamboStorage::new(&format!("http://{addr}"), "", TOKEN).unwrap();
    let erro = storage.write(Path::new("nota.md"), b"x").unwrap_err();
    assert_ne!(erro.kind(), io::ErrorKind::NotFound);
    assert!(
        erro.to_string().contains("Mocambo"),
        "erro offline nomeia o destino: {erro}"
    );
    assert!(!storage.exists(Path::new("nota.md")));
}

#[test]
fn mudanca_externa_entre_reler_e_gravar_vira_copia_de_conflito() {
    // TOCTOU da spec #55: a casca relê (hash confere), outro cliente grava,
    // e só então a casca grava. O If-Match tem que recusar e a casca grava a
    // cópia de conflito em vez de sobrescrever ou propagar erro.
    let dav = TestDav::start();
    let storage = dav.storage("Notas");
    storage.write(Path::new("nota.md"), b"base\n").unwrap();

    let shell = EditorShell::new(storage);
    let mut shell = shell;
    shell.register_editor(mandu_core::shell::EditorDescriptor {
        id: "markdown",
        extensions: &["md"],
        mime_types: &["text/markdown"],
    });
    let (_doc, mut session) = shell.open(Path::new("nota.md")).unwrap();

    // Outro cliente muda o destino depois da abertura: a casca detecta pelo
    // hash base ao reler, como no storage local.
    dav.external_write("/dav/Notas/nota.md", b"externo\n");
    let outcome = shell
        .save_at(&mut session, b"meu texto\n", "20261212-1600")
        .expect("conflito não é erro");
    assert!(outcome.is_conflict());
    assert_eq!(dav.stored("/dav/Notas/nota.md").unwrap(), b"externo\n");
    assert_eq!(
        dav.stored("/dav/Notas/nota.conflito-20261212-1600.md")
            .unwrap(),
        b"meu texto\n"
    );
}

/// Storage que simula outro cliente gravando exatamente entre a releitura de
/// conferência da casca e a escrita dela — a janela TOCTOU da spec #55.
struct SabotageStorage<'a> {
    inner: MocamboStorage,
    dav: &'a TestDav,
    armed: std::cell::Cell<bool>,
}

impl Storage for SabotageStorage<'_> {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.inner.read(path)
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        if self.armed.replace(false) {
            self.dav
                .external_write("/dav/Notas/nota.md", b"externo na janela\n");
        }
        self.inner.write(path, bytes)
    }

    fn exists(&self, path: &Path) -> bool {
        self.inner.exists(path)
    }
}

#[test]
fn janela_toctou_na_casca_vira_copia_de_conflito_sem_sobrescrever() {
    let dav = TestDav::start();
    let storage = dav.storage("Notas");
    storage.write(Path::new("nota.md"), b"base\n").unwrap();

    let sabotage = SabotageStorage {
        inner: storage,
        dav: &dav,
        armed: std::cell::Cell::new(false),
    };
    let mut shell = EditorShell::new(sabotage);
    shell.register_editor(mandu_core::shell::EditorDescriptor {
        id: "markdown",
        extensions: &["md"],
        mime_types: &["text/markdown"],
    });
    let (_doc, mut session) = shell.open(Path::new("nota.md")).unwrap();
    shell.storage().armed.set(true);

    let outcome = shell
        .save_at(&mut session, b"meu texto\n", "20261212-1600")
        .expect("412 na janela vira conflito, não erro");
    assert!(outcome.is_conflict(), "{outcome:?}");
    assert_eq!(
        dav.stored("/dav/Notas/nota.md").unwrap(),
        b"externo na janela\n",
        "versão externa não é sobrescrita"
    );
    assert_eq!(
        dav.stored("/dav/Notas/nota.conflito-20261212-1600.md")
            .unwrap(),
        b"meu texto\n"
    );
}

#[test]
fn escrita_condicional_recusa_quando_etag_mudou_apos_leitura() {
    // A janela TOCTOU em si, no nível do storage: leu (ETag guardado),
    // externo gravou, write com If-Match velho -> AlreadyExists, sem gravar.
    let dav = TestDav::start();
    let storage = dav.storage("");
    storage.write(Path::new("nota.md"), b"base\n").unwrap();
    assert_eq!(storage.read(Path::new("nota.md")).unwrap(), b"base\n");

    dav.external_write("/dav/nota.md", b"externo\n");
    let erro = storage.write(Path::new("nota.md"), b"meu\n").unwrap_err();
    assert_eq!(erro.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(dav.stored("/dav/nota.md").unwrap(), b"externo\n");

    // Depois de reler, o ETag novo permite gravar.
    assert_eq!(storage.read(Path::new("nota.md")).unwrap(), b"externo\n");
    storage.write(Path::new("nota.md"), b"meu\n").unwrap();
    assert_eq!(dav.stored("/dav/nota.md").unwrap(), b"meu\n");
}

#[test]
fn criacao_condicional_recusa_se_arquivo_apareceu() {
    let dav = TestDav::start();
    let storage = dav.storage("");
    assert!(!storage.exists(Path::new("nova.md")));
    dav.external_write("/dav/nova.md", b"apareceu\n");
    let erro = storage.write(Path::new("nova.md"), b"minha\n").unwrap_err();
    assert_eq!(erro.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(dav.stored("/dav/nova.md").unwrap(), b"apareceu\n");
}

#[test]
fn casca_salva_normal_no_mocambo_sem_falso_conflito() {
    let dav = TestDav::start();
    let storage = dav.storage("Notas");
    let mut shell = EditorShell::new(storage);
    shell.register_editor(mandu_core::shell::EditorDescriptor {
        id: "markdown",
        extensions: &["md"],
        mime_types: &["text/markdown"],
    });
    let mut session = shell.open_new(Path::new("nova.md"));
    let outcome = shell
        .save_at(&mut session, b"primeiro\n", "20261212-1600")
        .unwrap();
    assert!(matches!(outcome, SaveOutcome::Saved { .. }));
    let outcome = shell
        .save_at(&mut session, b"segundo\n", "20261212-1601")
        .unwrap();
    assert!(matches!(outcome, SaveOutcome::Saved { .. }));
    assert_eq!(dav.stored("/dav/Notas/nova.md").unwrap(), b"segundo\n");
}

#[test]
fn config_sem_token_na_variavel_falha_nomeando_a_variavel() {
    let mut config = ManduConfig::default();
    config.mocambo.url = Some("https://mocambo.exemplo.in".to_string());
    config.mocambo.token_env = Some("MANDU_MOCAMBO_TOKEN_QUE_NAO_EXISTE_57".to_string());
    let erro = MocamboStorage::from_config(&config).unwrap_err();
    assert!(
        erro.to_string()
            .contains("MANDU_MOCAMBO_TOKEN_QUE_NAO_EXISTE_57"),
        "erro nomeia a variável que falta: {erro}"
    );
}

#[test]
fn config_sem_url_falha_no_endpoint_antes_do_token() {
    // #137: sem URL em nenhuma fonte, o erro nomeado é o do endpoint —
    // a URL é pré-condição e é resolvida antes do token (sem URL nem se
    // chega a procurar token).
    let mut config = ManduConfig::default();
    config.mocambo.token_env = Some("MANDU_MOCAMBO_TOKEN_AUSENTE_127".to_string());
    let erro = MocamboStorage::from_config(&config).unwrap_err();
    assert_eq!(erro.kind(), std::io::ErrorKind::InvalidInput, "{erro}");
    assert!(
        erro.to_string().contains("MANDU_MOCAMBO_URL"),
        "erro nomeia onde configurar o endpoint: {erro}"
    );
}

#[test]
fn requisicoes_levam_bearer_e_user_agent_com_nome_da_instalacao() {
    // #127 (a): leitura/escrita/listagem contra o endpoint configurado
    // saem com Bearer e com User-Agent contendo o nome da instalação.
    let dav = TestDav::start();
    let storage = dav
        .storage("")
        .with_install_name(Some("mandu-tablet".to_string()));
    storage.write(Path::new("nota.md"), b"# Ola\n").unwrap();
    assert_eq!(storage.read(Path::new("nota.md")).unwrap(), b"# Ola\n");
    assert!(storage.exists(Path::new("nota.md")));
    // A listagem (PROPFIND) é provada à parte, na suíte do #132
    // (`listagem_propfind_atravessa_o_duble_e_lista_filhos_diretos`).

    let details = dav.request_details();
    assert!(
        details.len() >= 3,
        "escrita, leitura e existência chegaram ao dublê: {details:?}"
    );
    for detail in &details {
        assert!(
            detail.contains(&format!("authorization=Bearer {TOKEN}")),
            "toda requisição leva o Bearer: {detail}"
        );
        assert!(
            detail.contains("user-agent=Mandu/") && detail.contains("(mandu-tablet)"),
            "toda requisição leva o User-Agent com o nome da instalação: {detail}"
        );
    }
}

#[test]
fn user_agent_sem_nome_da_instalacao_nao_inventa_nome() {
    // #127: sem nome configurado, User-Agent é só `Mandu/<versão>` —
    // sem parêntese e sem nome padrão inventado.
    let dav = TestDav::start();
    let storage = dav.storage("");
    assert!(storage.install_name().is_none());
    assert!(storage.user_agent().starts_with("Mandu/"));
    assert!(
        !storage.user_agent().contains('('),
        "sem nome, sem parêntese: {}",
        storage.user_agent()
    );
    storage.write(Path::new("nota.md"), b"x").unwrap();
    let details = dav.request_details();
    assert!(
        details
            .iter()
            .all(|d| d.contains("user-agent=Mandu/") && !d.contains('(')),
        "{details:?}"
    );
}

#[test]
fn install_name_vazio_ou_em_branco_vira_ausencia() {
    // #127 ph7 (mutante morto): nome de instalação vazio/em branco não
    // pode virar User-Agent com parêntese vazio — vira ausência.
    let dav = TestDav::start();
    for nome in ["", "   "] {
        let storage = dav.storage("").with_install_name(Some(nome.to_string()));
        assert!(
            storage.install_name().is_none(),
            "nome {nome:?} devia virar ausência"
        );
        assert!(
            !storage.user_agent().contains('('),
            "sem nome, sem parêntese: {}",
            storage.user_agent()
        );
    }
    let storage = dav.storage("").with_install_name(None);
    assert!(storage.install_name().is_none());
}

#[test]
fn sem_token_from_config_erra_nomeado_e_nao_toca_o_duble() {
    // #127 (c): sem token → erro nomeado e zero requisições ao dublê.
    let dav = TestDav::start();
    let mut config = ManduConfig::default();
    config.mocambo.url = Some(dav.base_url.clone());
    config.mocambo.token_env = Some("MANDU_MOCAMBO_TOKEN_AUSENTE_127".to_string());
    let erro = MocamboStorage::from_config(&config).unwrap_err();
    assert!(
        erro.to_string().contains("MANDU_MOCAMBO_TOKEN_AUSENTE_127"),
        "erro nomeia a variável do token: {erro}"
    );
    assert!(
        dav.requests().is_empty(),
        "sem token é erro local, sem rede: {:?}",
        dav.requests()
    );
}

#[test]
fn from_config_sem_url_em_nenhuma_fonte_eh_erro_nomeado() {
    // #137: sem [mocambo] url nem MANDU_MOCAMBO_URL, não há endpoint —
    // erro nomeado (InvalidInput) dizendo o que falta e onde configurar.
    // Token presente (PATH, sempre definida e não secreta) isola a causa:
    // a falha é a ausência do endpoint. Só construção, sem rede.
    let mut config = ManduConfig::default();
    config.mocambo.token_env = Some("PATH".to_string());
    let erro = MocamboStorage::from_config(&config).unwrap_err();
    assert_eq!(erro.kind(), std::io::ErrorKind::InvalidInput, "{erro}");
    let msg = erro.to_string();
    assert!(
        msg.contains("MANDU_MOCAMBO_URL") && msg.contains("[mocambo]"),
        "erro nomeia as duas fontes do endpoint: {msg}"
    );
}

#[test]
fn from_config_url_em_branco_no_arquivo_eh_erro_nomeado() {
    // #137: url presente mas vazia/em branco no arquivo conta como
    // ausente — sem outra fonte, é o erro nomeado do endpoint, nunca um
    // base_url em branco nem um default embutido. Só construção, sem rede.
    for branco in ["", "   "] {
        let mut config = ManduConfig::default();
        config.mocambo.url = Some(branco.to_string());
        config.mocambo.token_env = Some("PATH".to_string());
        let erro = MocamboStorage::from_config(&config).unwrap_err();
        assert_eq!(
            erro.kind(),
            std::io::ErrorKind::InvalidInput,
            "url={branco:?}: {erro}"
        );
        assert!(
            erro.to_string().contains("MANDU_MOCAMBO_URL"),
            "url={branco:?}: {erro}"
        );
    }
}

#[test]
fn from_config_aplica_install_name_no_user_agent() {
    // #127: o install_name da seção [mocambo] chega ao User-Agent.
    // Só construção, sem rede (token via PATH, como no teste do default).
    let mut config = ManduConfig::default();
    config.mocambo.url = Some("https://cafofo.lohn.in".to_string());
    config.mocambo.install_name = Some("mandu-desktop".to_string());
    config.mocambo.token_env = Some("PATH".to_string());
    let storage = MocamboStorage::from_config(&config).expect("config com install_name");
    assert_eq!(storage.install_name(), Some("mandu-desktop"));
    assert!(
        storage.user_agent().contains("(mandu-desktop)"),
        "{}",
        storage.user_agent()
    );
}

#[test]
fn secao_mocambo_do_toml_carrega_sem_token() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[mocambo]\nurl = \"https://mocambo.exemplo.in\"\nroot = \"Drive/Notas\"\ninstall_name = \"mandu-tablet\"\n",
    )
    .unwrap();
    let config = ManduConfig::load_from_file(&path).expect("TOML com seção mocambo");
    assert_eq!(
        config.mocambo.url.as_deref(),
        Some("https://mocambo.exemplo.in")
    );
    assert_eq!(config.mocambo.root.as_deref(), Some("Drive/Notas"));
    assert_eq!(
        config.mocambo.install_name.as_deref(),
        Some("mandu-tablet"),
        "install_name da seção [mocambo] carrega do TOML (#127)"
    );
}

// ---------------------------------------------------------------------
// #128: casca sobre o storage remoto selecionado por configuração.
// A fábrica `SelectedStorage::from_config` com `storage = "mocambo"`
// devolve a variante remota, e a casca abre/edita/salva sobre ela.

use mandu_core::config::EditorStorage;
use mandu_core::shell::SelectedStorage;

const TOKEN_ENV_128: &str = "MANDU_MOCAMBO_TOKEN_TESTE_128";

fn config_remota_128(dav: &TestDav, root: &str) -> ManduConfig {
    std::env::set_var(TOKEN_ENV_128, TOKEN);
    let mut config = ManduConfig {
        storage: EditorStorage::Mocambo,
        ..Default::default()
    };
    config.mocambo.url = Some(dav.base_url.clone());
    config.mocambo.root = Some(root.to_string());
    config.mocambo.token_env = Some(TOKEN_ENV_128.to_string());
    config
}

fn shell_remota_128(dav: &TestDav, root: &str) -> EditorShell<SelectedStorage> {
    let storage = SelectedStorage::from_config(&config_remota_128(dav, root))
        .expect("fábrica com seleção remota");
    assert!(
        matches!(storage, SelectedStorage::Mocambo(_)),
        "seleção mocambo devolve a variante remota"
    );
    let mut shell = EditorShell::new(storage);
    shell.register_editor(mandu_core::shell::EditorDescriptor {
        id: "markdown",
        extensions: &["md"],
        mime_types: &["text/markdown"],
    });
    shell
}

#[test]
fn casca_remota_selecionada_abre_edita_e_salva_no_duble() {
    let dav = TestDav::start();
    dav.external_write("/dav/Notas/nota.md", b"# base\n");
    let shell = shell_remota_128(&dav, "Notas");

    let (doc, mut session) = shell.open(Path::new("nota.md")).expect("abrir remoto");
    assert_eq!(doc.bytes, b"# base\n");

    let outcome = shell
        .save_at(&mut session, b"# editado\n", "20261229-1000")
        .expect("salvar remoto");
    assert!(matches!(outcome, SaveOutcome::Saved { .. }));
    assert_eq!(
        dav.stored("/dav/Notas/nota.md").unwrap(),
        b"# editado\n",
        "conteúdo editado conferido no dublê"
    );
}

#[test]
fn casca_remota_selecionada_cria_arquivo_novo_no_duble() {
    let dav = TestDav::start();
    let shell = shell_remota_128(&dav, "Notas");
    let mut session = shell.open_new(Path::new("nova.md"));
    let outcome = shell
        .save_at(&mut session, b"# nova\n", "20261229-1001")
        .expect("criar remoto");
    assert!(matches!(outcome, SaveOutcome::Saved { .. }));
    assert_eq!(dav.stored("/dav/Notas/nova.md").unwrap(), b"# nova\n");
}

#[test]
fn casca_remota_selecionada_conflito_externo_vira_copia_sem_sobrescrever() {
    let dav = TestDav::start();
    dav.external_write("/dav/Notas/nota.md", b"# base\n");
    let shell = shell_remota_128(&dav, "Notas");
    let (_doc, mut session) = shell.open(Path::new("nota.md")).expect("abrir remoto");

    // Mudança externa entre abrir e salvar: cópia de conflito, e o
    // conteúdo externo fica intacto no dublê.
    dav.external_write("/dav/Notas/nota.md", b"# externo\n");
    let outcome = shell
        .save_at(&mut session, b"# meu\n", "20261229-1002")
        .expect("conflito não é erro");
    assert!(outcome.is_conflict(), "{outcome:?}");
    assert_eq!(dav.stored("/dav/Notas/nota.md").unwrap(), b"# externo\n");
    assert_eq!(
        dav.stored("/dav/Notas/nota.conflito-20261229-1002.md")
            .unwrap(),
        b"# meu\n"
    );
}

#[test]
fn casca_remota_selecionada_offline_erra_nomeado_ao_abrir_e_salvar() {
    // Servidor fora do ar: abrir e salvar falham com o erro nomeado do
    // storage, e nada é gravado (sem cache nem fila silenciosa).
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    std::env::set_var(TOKEN_ENV_128, TOKEN);
    let mut config = ManduConfig {
        storage: EditorStorage::Mocambo,
        ..Default::default()
    };
    config.mocambo.url = Some(format!("http://{addr}"));
    config.mocambo.token_env = Some(TOKEN_ENV_128.to_string());
    let storage = SelectedStorage::from_config(&config).expect("construção não toca a rede");
    let mut shell = EditorShell::new(storage);
    shell.register_editor(mandu_core::shell::EditorDescriptor {
        id: "markdown",
        extensions: &["md"],
        mime_types: &["text/markdown"],
    });

    let erro = shell.open(Path::new("nota.md")).unwrap_err();
    assert!(
        erro.to_string().contains("Mocambo inacessível"),
        "abrir offline nomeia o destino: {erro}"
    );
    let mut session = shell.open_new(Path::new("nova.md"));
    let erro = shell
        .save_at(&mut session, b"x", "20261229-1003")
        .unwrap_err();
    assert!(
        erro.to_string().contains("Mocambo inacessível"),
        "salvar offline nomeia o destino: {erro}"
    );
}

#[test]
fn fabrica_remota_sem_token_erra_nomeado_e_nao_toca_o_duble() {
    let dav = TestDav::start();
    let mut config = ManduConfig {
        storage: EditorStorage::Mocambo,
        ..Default::default()
    };
    config.mocambo.url = Some(dav.base_url.clone());
    config.mocambo.token_env = Some("MANDU_MOCAMBO_TOKEN_AUSENTE_128".to_string());
    let erro = SelectedStorage::from_config(&config).unwrap_err();
    assert!(
        erro.to_string().contains("MANDU_MOCAMBO_TOKEN_AUSENTE_128"),
        "erro nomeia a variável do token: {erro}"
    );
    assert!(
        dav.requests().is_empty(),
        "sem token é erro local, sem rede: {:?}",
        dav.requests()
    );
}
// ---------------------------------------------------------------------------
// #129: prova de conexão nomeada (probe_connection) e estado do token —
// a base da tela de configuração do storage. Os vereditos são os do
// aceite do ticket: ok, token recusado (401), sem token e servidor
// inacessível, mais raiz não encontrada e configuração inválida.

use mandu_core::mocambo::{probe_connection, token_env_name, token_present, ConnectionVerdict};

const TOKEN_ENV_129: &str = "MANDU_MOCAMBO_TOKEN_TESTE_129";
const TOKEN_ENV_129_AUSENTE: &str = "MANDU_MOCAMBO_TOKEN_TESTE_129_AUSENTE";

fn config_prova_129(url: &str, root: &str, token_env: &str) -> ManduConfig {
    let mut config = ManduConfig::default();
    config.mocambo.url = Some(url.to_string());
    config.mocambo.root = Some(root.to_string());
    config.mocambo.token_env = Some(token_env.to_string());
    config
}

#[test]
fn prova_de_conexao_ok_quando_a_raiz_responde() {
    let dav = TestDav::start();
    std::env::set_var(TOKEN_ENV_129, TOKEN);
    let config = config_prova_129(&dav.base_url, "Notas", TOKEN_ENV_129);
    let veredito = probe_connection(&config);
    assert_eq!(veredito, ConnectionVerdict::Ok);
    assert!(
        dav.requests().iter().any(|r| r == "PROPFIND /dav/Notas"),
        "a prova é um PROPFIND na coleção raiz: {:?}",
        dav.requests()
    );
}

#[test]
fn prova_de_conexao_sem_token_nao_toca_o_duble() {
    let dav = TestDav::start();
    std::env::remove_var(TOKEN_ENV_129_AUSENTE);
    let config = config_prova_129(&dav.base_url, "Notas", TOKEN_ENV_129_AUSENTE);
    let veredito = probe_connection(&config);
    assert_eq!(
        veredito,
        ConnectionVerdict::SemToken {
            variavel: TOKEN_ENV_129_AUSENTE.to_string()
        }
    );
    assert!(
        dav.requests().is_empty(),
        "sem token, nenhuma requisição: {:?}",
        dav.requests()
    );
}

#[test]
fn prova_de_conexao_token_recusado_quando_duble_responde_401() {
    let dav = TestDav::start();
    std::env::set_var(TOKEN_ENV_129, "token-errado");
    let config = config_prova_129(&dav.base_url, "Notas", TOKEN_ENV_129);
    assert_eq!(probe_connection(&config), ConnectionVerdict::TokenRecusado);
    std::env::set_var(TOKEN_ENV_129, TOKEN);
}

#[test]
fn prova_de_conexao_inacessivel_quando_servidor_fora_do_ar() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    std::env::set_var(TOKEN_ENV_129, TOKEN);
    let config = config_prova_129(&format!("http://{addr}"), "Notas", TOKEN_ENV_129);
    assert_eq!(probe_connection(&config), ConnectionVerdict::Inacessivel);
}

#[test]
fn prova_de_conexao_raiz_nao_encontrada_quando_duble_responde_404() {
    let dav = TestDav::start();
    std::env::set_var(TOKEN_ENV_129, TOKEN);
    let config = config_prova_129(&dav.base_url, "raiz-ausente", TOKEN_ENV_129);
    assert_eq!(
        probe_connection(&config),
        ConnectionVerdict::RaizNaoEncontrada
    );
}

#[test]
fn prova_de_conexao_config_invalida_quando_url_invalida() {
    std::env::set_var(TOKEN_ENV_129, TOKEN);
    let config = config_prova_129("url-sem-esquema", "Notas", TOKEN_ENV_129);
    let veredito = probe_connection(&config);
    assert!(
        matches!(veredito, ConnectionVerdict::ConfigInvalida(_)),
        "URL sem esquema é configuração inválida nomeada: {veredito:?}"
    );
}

#[test]
fn prova_de_conexao_erro_inesperado_do_servidor_nao_eh_inacessivel() {
    // Um 500 do servidor não é erro de transporte: o veredito nomeia
    // a resposta inesperada (ConfigInvalida com o motivo), e não cai
    // no Inacessivel, que é só do erro "Mocambo inacessível".
    let dav = TestDav::start();
    std::env::set_var(TOKEN_ENV_129, TOKEN);
    let config = config_prova_129(&dav.base_url, "raiz-quebrada", TOKEN_ENV_129);
    let veredito = probe_connection(&config);
    match &veredito {
        ConnectionVerdict::ConfigInvalida(motivo) => {
            assert!(
                motivo.contains("HTTP 500"),
                "o motivo nomeia a resposta inesperada: {motivo}"
            );
        }
        outro => panic!("500 do servidor é ConfigInvalida, não {outro:?}"),
    }
}

#[test]
fn estado_do_token_nomeia_a_variavel_e_a_presenca() {
    let mut config = ManduConfig::default();
    assert_eq!(token_env_name(&config), "MANDU_MOCAMBO_TOKEN");

    std::env::remove_var(TOKEN_ENV_129_AUSENTE);
    config.mocambo.token_env = Some(TOKEN_ENV_129_AUSENTE.to_string());
    assert_eq!(token_env_name(&config), TOKEN_ENV_129_AUSENTE);
    assert!(!token_present(&config), "variável ausente = sem token");

    std::env::set_var(TOKEN_ENV_129, TOKEN);
    config.mocambo.token_env = Some(TOKEN_ENV_129.to_string());
    assert!(
        token_present(&config),
        "variável presente = token configurado"
    );

    std::env::set_var(TOKEN_ENV_129, "   ");
    assert!(!token_present(&config), "variável em branco = sem token");
    std::env::set_var(TOKEN_ENV_129, TOKEN);
}

#[test]
fn vereditos_da_prova_tem_mensagens_nomeadas_e_sem_segredo() {
    let vereditos = [
        ConnectionVerdict::Ok,
        ConnectionVerdict::SemToken {
            variavel: TOKEN_ENV_129.to_string(),
        },
        ConnectionVerdict::TokenRecusado,
        ConnectionVerdict::RaizNaoEncontrada,
        ConnectionVerdict::Inacessivel,
        ConnectionVerdict::ConfigInvalida("motivo de teste".to_string()),
    ];
    let mensagens: Vec<String> = vereditos.iter().map(|v| v.message()).collect();
    for (i, mensagem) in mensagens.iter().enumerate() {
        assert!(!mensagem.trim().is_empty(), "veredito {i} tem mensagem");
        assert!(
            !mensagem.contains(TOKEN),
            "mensagem nunca vaza o token: {mensagem}"
        );
        for (j, outra) in mensagens.iter().enumerate() {
            if i != j {
                assert_ne!(mensagem, outra, "cada veredito tem a sua mensagem");
            }
        }
    }
    assert!(
        mensagens[1].contains(TOKEN_ENV_129),
        "sem token nomeia a variável"
    );
    assert!(
        mensagens[5].contains("motivo de teste"),
        "config inválida carrega o motivo"
    );
}
