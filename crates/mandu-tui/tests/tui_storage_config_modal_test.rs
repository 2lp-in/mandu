//! Tela de configuração do storage (#129): o modal Ctrl+K edita a seção
//! `[mocambo]` da configuração (URL, raiz, nome da instalação, variável
//! do token), mostra o estado do token sem nunca mostrar o valor, salva
//! pelo caminho do core e testa a conexão com veredito nomeado.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use mandu_core::config::ManduConfig;
use mandu_tui::app::TuiApp;
use ratatui::backend::TestBackend;
use ratatui::Terminal;

const TOKEN_ENV_TUI_129: &str = "MANDU_MOCAMBO_TOKEN_TUI_129";
const TOKEN_ENV_TUI_129_AUSENTE: &str = "MANDU_MOCAMBO_TOKEN_TUI_129_AUSENTE";

fn ctrl(letra: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(letra), KeyModifiers::CONTROL)
}

fn tecla(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn app_com_config_mocambo() -> TuiApp<'static> {
    let mut app = TuiApp::default();
    app.config.mocambo.url = Some("https://cafofo.exemplo".to_string());
    app.config.mocambo.root = Some("Drive/Notas".to_string());
    app.config.mocambo.install_name = Some("mandu-tablet".to_string());
    app.config.mocambo.token_env = Some(TOKEN_ENV_TUI_129.to_string());
    app
}

#[test]
fn modal_storage_abre_com_ctrl_k_populando_os_campos() {
    let mut app = app_com_config_mocambo();
    assert!(!app.is_storage_config_open, "modal inicia fechado");

    app.handle_key(ctrl('k'));
    assert!(app.is_storage_config_open, "Ctrl+K abre o modal do storage");
    assert_eq!(app.storage_config.url, "https://cafofo.exemplo");
    assert_eq!(app.storage_config.root, "Drive/Notas");
    assert_eq!(app.storage_config.install_name, "mandu-tablet");
    assert_eq!(app.storage_config.token_env, TOKEN_ENV_TUI_129);
    assert_eq!(app.storage_config.field_index, 0);
}

#[test]
fn modal_storage_mostra_estado_do_token_sem_o_valor() {
    std::env::set_var(TOKEN_ENV_TUI_129, "segredo-de-teste-129");
    let mut app = app_com_config_mocambo();
    app.handle_key(ctrl('k'));
    assert!(
        app.storage_config.token_state.contains("configurado"),
        "estado diz que há token: {}",
        app.storage_config.token_state
    );
    assert!(
        app.storage_config.token_state.contains(TOKEN_ENV_TUI_129),
        "estado nomeia a variável: {}",
        app.storage_config.token_state
    );
    assert!(
        !app.storage_config
            .token_state
            .contains("segredo-de-teste-129"),
        "o valor do token nunca aparece"
    );

    std::env::remove_var(TOKEN_ENV_TUI_129_AUSENTE);
    let mut app = TuiApp::default();
    app.config.mocambo.token_env = Some(TOKEN_ENV_TUI_129_AUSENTE.to_string());
    app.handle_key(ctrl('k'));
    assert!(
        app.storage_config.token_state.contains("ausente"),
        "sem a variável, o estado é ausente: {}",
        app.storage_config.token_state
    );
}

#[test]
fn modal_storage_edita_campos_e_navega_com_tab() {
    let mut app = app_com_config_mocambo();
    app.handle_key(ctrl('k'));

    // Campo 0 (URL): digitar acrescenta ao fim.
    for c in "/x".chars() {
        app.handle_key(tecla(KeyCode::Char(c)));
    }
    assert_eq!(app.storage_config.url, "https://cafofo.exemplo/x");

    // Backspace apaga.
    app.handle_key(tecla(KeyCode::Backspace));
    app.handle_key(tecla(KeyCode::Backspace));
    assert_eq!(app.storage_config.url, "https://cafofo.exemplo");

    // Tab vai à raiz (campo 1) e a edição cai nela.
    app.handle_key(tecla(KeyCode::Tab));
    assert_eq!(app.storage_config.field_index, 1);
    app.handle_key(tecla(KeyCode::Char('!')));
    assert!(app.storage_config.root.ends_with('!'));
    assert_eq!(app.storage_config.url, "https://cafofo.exemplo");

    // Shift+Tab volta; Tab no último campo (3) retorna ao primeiro.
    app.handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    assert_eq!(app.storage_config.field_index, 0);
    app.storage_config.field_index = 3;
    app.handle_key(tecla(KeyCode::Tab));
    assert_eq!(app.storage_config.field_index, 0);
}

#[test]
fn modal_storage_esc_fecha_sem_salvar() {
    let mut app = app_com_config_mocambo();
    app.handle_key(ctrl('k'));
    app.handle_key(tecla(KeyCode::Char('z')));
    app.handle_key(tecla(KeyCode::Esc));
    assert!(!app.is_storage_config_open, "Esc fecha o modal");
    assert_eq!(
        app.config.mocambo.url.as_deref(),
        Some("https://cafofo.exemplo"),
        "editar sem salvar não toca a configuração"
    );
}

#[test]
fn modal_storage_salvar_persiste_a_secao_mocambo_sem_valor_de_token() {
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("XDG_CONFIG_HOME", dir.path());
    std::env::set_var(TOKEN_ENV_TUI_129, "segredo-de-teste-129");

    let mut app = app_com_config_mocambo();
    app.handle_key(ctrl('k'));
    // Troca a URL: limpa o campo com Backspaces e digita a nova.
    let atual = app.storage_config.url.len();
    for _ in 0..atual {
        app.handle_key(tecla(KeyCode::Backspace));
    }
    for c in "https://cafofo.novo".chars() {
        app.handle_key(tecla(KeyCode::Char(c)));
    }
    app.handle_key(ctrl('s'));

    let path = dir.path().join("mandu").join("config.toml");
    let texto = std::fs::read_to_string(&path).expect("salvar cria o config.toml global");
    assert!(texto.contains("[mocambo]"), "seção gravada: {texto}");
    assert!(
        texto.contains("https://cafofo.novo"),
        "URL nova gravada: {texto}"
    );
    assert!(
        !texto.contains("segredo-de-teste-129"),
        "o valor do token nunca é gravado: {texto}"
    );
    assert!(
        app.status_message
            .as_deref()
            .is_some_and(|s| s.contains("configuração do storage salva")),
        "status confirma o salvamento: {:?}",
        app.status_message
    );

    let recarregada = ManduConfig::load_from_file(&path).expect("config recarrega");
    assert_eq!(
        recarregada.mocambo.url.as_deref(),
        Some("https://cafofo.novo")
    );
    assert_eq!(recarregada.mocambo.root.as_deref(), Some("Drive/Notas"));
    assert_eq!(
        app.config.mocambo.url.as_deref(),
        Some("https://cafofo.novo"),
        "a configuração em memória acompanha o que foi salvo"
    );
    std::env::remove_var("XDG_CONFIG_HOME");
}

#[cfg(not(feature = "storage-mocambo"))]
#[test]
fn modal_storage_testar_sem_a_feature_nomeia_a_feature() {
    let mut app = app_com_config_mocambo();
    app.handle_key(ctrl('k'));
    app.handle_key(tecla(KeyCode::Enter));
    let veredito = app
        .storage_config
        .verdict
        .expect("testar produz veredito nomeado");
    assert!(
        veredito.contains("storage-mocambo"),
        "sem a feature, o veredito nomeia a feature ausente: {veredito}"
    );
}

#[cfg(feature = "storage-mocambo")]
#[test]
fn modal_storage_testar_sem_token_mostra_veredito_nomeado() {
    std::env::remove_var(TOKEN_ENV_TUI_129_AUSENTE);
    let mut app = TuiApp::default();
    app.config.mocambo.url = Some("https://cafofo.exemplo".to_string());
    app.config.mocambo.token_env = Some(TOKEN_ENV_TUI_129_AUSENTE.to_string());
    app.handle_key(ctrl('k'));
    app.handle_key(tecla(KeyCode::Enter));
    let veredito = app.storage_config.verdict.expect("testar produz veredito");
    assert!(
        veredito.contains("Sem token"),
        "veredito nomeado de ausência: {veredito}"
    );
    assert!(veredito.contains(TOKEN_ENV_TUI_129_AUSENTE));
}

#[cfg(feature = "storage-mocambo")]
#[test]
fn modal_storage_testar_inacessivel_mostra_veredito_nomeado() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    std::env::set_var(TOKEN_ENV_TUI_129, "segredo-de-teste-129");
    let mut app = TuiApp::default();
    app.config.mocambo.url = Some(format!("http://{addr}"));
    app.config.mocambo.token_env = Some(TOKEN_ENV_TUI_129.to_string());
    app.handle_key(ctrl('k'));
    app.handle_key(tecla(KeyCode::Enter));
    let veredito = app.storage_config.verdict.expect("testar produz veredito");
    assert!(
        veredito.contains("inacessível"),
        "veredito nomeado de servidor fora do ar: {veredito}"
    );
}

#[test]
fn modal_storage_renderiza_titulo_e_marcador_do_campo_em_foco() {
    // A renderização do modal também é comportamento: o título
    // aparece e o marcador ▸ fica no campo em foco (o 0, ao abrir),
    // não nos demais.
    let mut app = app_com_config_mocambo();
    app.handle_key(ctrl('k'));
    assert!(app.is_storage_config_open);

    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| mandu_tui::ui::render_app(&app, f))
        .unwrap();
    let content = format!("{:?}", terminal.backend().buffer());

    assert!(
        content.contains("Configuração do Storage"),
        "o modal renderiza o título: {content}"
    );
    assert!(
        content.contains("▸ URL do Cafofo"),
        "o campo em foco (URL) leva o marcador: {content}"
    );
    assert!(
        !content.contains("▸ Raiz no espaço"),
        "campo fora de foco não leva o marcador: {content}"
    );
}
