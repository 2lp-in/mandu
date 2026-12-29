//! Seleção de storage da casca por configuração (#128): a usuária escolhe
//! `storage = "local"` (padrão histórico) ou `storage = "mocambo"` no
//! `config.toml`, e a fábrica `SelectedStorage::from_config` devolve o
//! storage da casca. Sem a feature `storage-mocambo`, selecionar o remoto
//! é erro nomeado na fábrica, sem rede — nunca fallback silencioso.

use mandu_core::config::{EditorStorage, ManduConfig};
use mandu_core::shell::{EditorDescriptor, EditorShell, SaveOutcome, SelectedStorage};
use std::path::Path;
use tempfile::tempdir;

const MARKDOWN: EditorDescriptor = EditorDescriptor {
    id: "markdown",
    extensions: &["md"],
    mime_types: &["text/markdown"],
};

#[test]
fn selecao_ausente_no_config_e_local() {
    assert_eq!(ManduConfig::default().storage, EditorStorage::Local);
}

#[test]
fn toml_carrega_a_selecao_de_storage() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");

    std::fs::write(&path, "storage = \"mocambo\"\n").unwrap();
    let config = ManduConfig::load_from_file(&path).expect("TOML com storage mocambo");
    assert_eq!(config.storage, EditorStorage::Mocambo);

    std::fs::write(&path, "storage = \"local\"\n").unwrap();
    let config = ManduConfig::load_from_file(&path).expect("TOML com storage local");
    assert_eq!(config.storage, EditorStorage::Local);
}

#[test]
fn toml_com_storage_desconhecido_falha_na_carga() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "storage = \"nuvem\"\n").unwrap();
    assert!(
        ManduConfig::load_from_file(&path).is_err(),
        "valor fora do enum tem que falhar alto, não cair no padrão"
    );
}

#[test]
fn fabrica_com_selecao_local_abre_e_salva_em_disco() {
    let dir = tempdir().unwrap();
    let storage = SelectedStorage::from_config(&ManduConfig::default())
        .expect("seleção local constrói sem rede");
    assert!(
        matches!(storage, SelectedStorage::Local(_)),
        "seleção padrão é o storage local"
    );
    let mut shell = EditorShell::new(storage);
    shell.register_editor(MARKDOWN);

    let path = dir.path().join("nota.md");
    let mut session = shell.open_new(&path);
    let outcome = shell
        .save_at(&mut session, b"# local\n", "20261229-0900")
        .expect("salvar local");
    assert!(matches!(outcome, SaveOutcome::Saved { .. }));

    let (doc, _session) = shell.open(&path).expect("reabrir local");
    assert_eq!(doc.bytes, b"# local\n");
    assert_eq!(doc.meta.name, "nota.md");
}

#[test]
fn fabrica_com_selecao_local_ignora_secao_mocambo() {
    // Seleção local não constrói o storage remoto nem lê o token: a
    // seção [mocambo] pode estar incompleta que o local não tropeça.
    let mut config = ManduConfig::default();
    config.mocambo.token_env = Some("MANDU_MOCAMBO_TOKEN_QUE_NAO_EXISTE_128".to_string());
    let storage = SelectedStorage::from_config(&config).expect("local não depende do remoto");
    assert!(matches!(storage, SelectedStorage::Local(_)));
}

#[cfg(not(feature = "storage-mocambo"))]
#[test]
fn fabrica_mocambo_sem_a_feature_erra_nomeado() {
    // Sem a feature, o remoto não existe neste binário: a fábrica falha
    // nomeando a feature, sem rede e sem cair no local em silêncio.
    let config = ManduConfig {
        storage: EditorStorage::Mocambo,
        ..Default::default()
    };
    let erro = SelectedStorage::from_config(&config).unwrap_err();
    assert!(
        erro.to_string().contains("storage-mocambo"),
        "erro nomeia a feature ausente: {erro}"
    );
}

#[test]
fn caminho_do_contrato_nao_muda_para_o_editor() {
    // A casca sobre o storage selecionado entrega o mesmo Document de
    // sempre: metadados derivados do caminho e os bytes do destino.
    let dir = tempdir().unwrap();
    let path = dir.path().join("anotação.md");
    std::fs::write(&path, "conteúdo").unwrap();
    let storage = SelectedStorage::from_config(&ManduConfig::default()).unwrap();
    let mut shell = EditorShell::new(storage);
    shell.register_editor(MARKDOWN);
    let (doc, session) = shell.open(&path).expect("abrir pelo storage selecionado");
    assert_eq!(doc.bytes, "conteúdo".as_bytes());
    assert_eq!(session.path(), path.as_path());
    let _ = Path::new("anotação.md");
}
