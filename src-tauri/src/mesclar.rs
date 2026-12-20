//! Junta pastas parecidas, de dois jeitos:
//! - `mesclar`: move para o destino os arquivos que só existem na origem e
//!   manda a origem para a lixeira;
//! - `unir`: cria uma pasta nova com tudo de A e o que só existe em B, e manda
//!   A e B para a lixeira.
//!
//! Segurança, em ordem:
//! 1. compara de novo na hora (não confia em resultado antigo da interface);
//! 2. move sem sobrescrever: nome já ocupado no destino vira "nome (2).ext";
//! 3. compara de novo depois de mover: uma pasta só vai para a lixeira se TODO
//!    o conteúdo dela existir no destino. Se algo falhar no meio, o que já foi
//!    movido fica no destino e nada vai para a lixeira.
//!
//! Os arquivos são MOVIDOS (não copiados): não precisa de espaço extra em disco.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::busca::{comparar_pastas, listar, Progresso, Relator, UsoCache};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultadoMesclagem {
    /// Arquivos movidos da origem para o destino.
    pub movidos: usize,
    /// Quantos precisaram de outro nome por já existir um arquivo com o mesmo nome.
    pub renomeados: usize,
    /// Onde cada arquivo movido foi parar.
    pub novos_caminhos: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultadoUniao {
    /// Caminho da pasta criada.
    pub nova: String,
    /// Arquivos de A movidos para a nova pasta (todos).
    pub de_a: usize,
    /// Arquivos de B movidos (só os que não existiam em A).
    pub de_b: usize,
    /// Quantos precisaram de outro nome por já existir um arquivo com o mesmo nome.
    pub renomeados: usize,
}

/// O que fazer com as pastas que já foram esvaziadas/conferidas. Na prática é a
/// lixeira do sistema; nos testes, uma função que só registra.
type Descartar<'a> = &'a dyn Fn(&[&Path]) -> Result<(), String>;

fn para_a_lixeira(pastas: &[&Path]) -> Result<(), String> {
    trash::delete_all(pastas).map_err(|e| e.to_string())
}

/// Primeiro caminho livre: `x.jpg`, `x (2).jpg`, `x (3).jpg`...
fn caminho_livre(desejado: PathBuf) -> PathBuf {
    if !desejado.exists() {
        return desejado;
    }
    let pasta = desejado.parent().map(Path::to_path_buf).unwrap_or_default();
    let base = desejado
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let extensao = desejado
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (2u32..)
        .map(|n| pasta.join(format!("{base} ({n}){extensao}")))
        .find(|p| !p.exists())
        .expect("sempre há um nome livre")
}

/// Move sem sobrescrever. Entre discos diferentes, copia (mantendo a data de
/// modificação) e só então apaga o original.
fn mover(de: &Path, para: &Path) -> io::Result<()> {
    if para.exists() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "destino já existe"));
    }
    match fs::rename(de, para) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            let mut origem = File::open(de)?;
            let mut destino = File::options().write(true).create_new(true).open(para)?;
            io::copy(&mut origem, &mut destino)?;
            if let Ok(data) = origem.metadata().and_then(|m| m.modified()) {
                let _ = destino.set_modified(data);
            }
            destino.sync_all()?;
            fs::remove_file(de)
        }
        Err(e) => Err(e),
    }
}

#[derive(Default)]
struct Movidos {
    renomeados: usize,
    novos_caminhos: Vec<String>,
}

/// Move `caminhos` (arquivos dentro de `origem`) para `destino`, mantendo as
/// subpastas e sem sobrescrever. O cache de hashes acompanha os arquivos.
fn mover_arquivos(
    origem: &Path,
    destino: &Path,
    caminhos: &[String],
    cache: Option<UsoCache>,
    relatar: Relator,
) -> Result<Movidos, String> {
    let total = caminhos.len();
    let mut movidos = Movidos::default();
    let mut pares: Vec<(String, String)> = Vec::with_capacity(total);
    let mut erro = None;

    for (i, caminho) in caminhos.iter().enumerate() {
        let de = Path::new(caminho);
        let passo = || -> Result<(PathBuf, bool), String> {
            let relativo = de
                .strip_prefix(origem)
                .map_err(|_| format!("{} não está dentro de {}", de.display(), origem.display()))?;
            let desejado = destino.join(relativo);
            let alvo = caminho_livre(desejado.clone());
            if let Some(pasta) = alvo.parent() {
                fs::create_dir_all(pasta).map_err(|e| e.to_string())?;
            }
            mover(de, &alvo).map_err(|e| e.to_string())?;
            let renomeado = alvo != desejado;
            Ok((alvo, renomeado))
        };
        match passo() {
            Ok((alvo, renomeado)) => {
                movidos.renomeados += usize::from(renomeado);
                let alvo = alvo.to_string_lossy().into_owned();
                pares.push((caminho.clone(), alvo.clone()));
                movidos.novos_caminhos.push(alvo);
                relatar(Progresso { fase: "movendo", atual: i + 1, total });
            }
            Err(e) => {
                erro = Some(format!(
                    "Erro ao mover {}: {e}. {} arquivo(s) já tinham sido movidos para {}; \
                     nada foi para a lixeira.",
                    de.display(),
                    movidos.novos_caminhos.len(),
                    destino.display()
                ));
                break;
            }
        }
    }

    // Mesmo se parou no meio: o que foi movido leva o hash junto.
    if let Some(uso) = cache {
        uso.cache.renomear(&pares);
    }
    match erro {
        Some(e) => Err(e),
        None => Ok(movidos),
    }
}

/// Todo o conteúdo de `origem` existe em `destino`? (comparando agora)
fn conferir(origem: &Path, destino: &Path, cache: Option<UsoCache>, relatar: Relator) -> Result<(), String> {
    let faltando = comparar_pastas(origem, destino, cache, relatar).somente_a;
    if faltando.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{} arquivo(s) de {} não existem em {} (ex.: {}). Nada foi para a lixeira.",
        faltando.len(),
        origem.display(),
        destino.display(),
        faltando[0]
    ))
}

fn canonica(p: &Path) -> Result<PathBuf, String> {
    p.canonicalize().map_err(|e| format!("{}: {e}", p.display()))
}

/// Recusa pastas iguais ou uma dentro da outra.
fn independentes(a: &Path, b: &Path) -> Result<(PathBuf, PathBuf), String> {
    let (ca, cb) = (canonica(a)?, canonica(b)?);
    if ca == cb {
        return Err("As duas pastas são a mesma.".into());
    }
    if ca.starts_with(&cb) || cb.starts_with(&ca) {
        return Err("Uma pasta está dentro da outra: não dá para juntar.".into());
    }
    Ok((ca, cb))
}

/// Move para `destino` o que só existe em `origem` e manda `origem` para a lixeira.
pub fn mesclar(
    origem: &Path,
    destino: &Path,
    cache: Option<UsoCache>,
    relatar: Relator,
) -> Result<ResultadoMesclagem, String> {
    mesclar_com(origem, destino, cache, relatar, &para_a_lixeira)
}

fn mesclar_com(
    origem: &Path,
    destino: &Path,
    cache: Option<UsoCache>,
    relatar: Relator,
    descartar: Descartar,
) -> Result<ResultadoMesclagem, String> {
    independentes(origem, destino)?;

    let somente_origem = comparar_pastas(origem, destino, cache, relatar).somente_a;
    let movidos = mover_arquivos(origem, destino, &somente_origem, cache, relatar)?;
    conferir(origem, destino, cache, relatar)?;
    descartar(&[origem]).map_err(|e| {
        format!(
            "Os arquivos foram movidos, mas não deu para mover {} para a lixeira: {e}",
            origem.display()
        )
    })?;

    Ok(ResultadoMesclagem {
        movidos: somente_origem.len(),
        renomeados: movidos.renomeados,
        novos_caminhos: movidos.novos_caminhos,
    })
}

/// Cria `nova` com tudo de `a` e o que só existe em `b`; manda `a` e `b` para a lixeira.
pub fn unir(
    a: &Path,
    b: &Path,
    nova: &Path,
    cache: Option<UsoCache>,
    relatar: Relator,
) -> Result<ResultadoUniao, String> {
    unir_com(a, b, nova, cache, relatar, &para_a_lixeira)
}

fn unir_com(
    a: &Path,
    b: &Path,
    nova: &Path,
    cache: Option<UsoCache>,
    relatar: Relator,
    descartar: Descartar,
) -> Result<ResultadoUniao, String> {
    let (ca, cb) = independentes(a, b)?;

    if nova.exists() {
        return Err(format!("Já existe {}. Escolha outro nome.", nova.display()));
    }
    let nome = nova.file_name().ok_or("Nome da nova pasta inválido.")?;
    let pai = nova.parent().filter(|p| !p.as_os_str().is_empty()).ok_or("Local da nova pasta inválido.")?;
    let nova_canonica = canonica(pai)?.join(nome);
    if nova_canonica.starts_with(&ca) || nova_canonica.starts_with(&cb) {
        return Err("A nova pasta não pode ficar dentro de A nem de B: as duas vão para a lixeira.".into());
    }
    fs::create_dir(nova).map_err(|e| format!("Não deu para criar {}: {e}", nova.display()))?;

    // 1. Tudo de A.
    let todos_de_a: Vec<String> = listar(a).iter().map(|x| x.caminho_str()).collect();
    let de_a = mover_arquivos(a, nova, &todos_de_a, cache, relatar)?;
    // 2. De B, só o que ainda não está lá (por conteúdo).
    let somente_b = comparar_pastas(b, nova, cache, relatar).somente_a;
    let de_b = mover_arquivos(b, nova, &somente_b, cache, relatar)?;
    // 3. Confere as duas antes de apagar.
    conferir(a, nova, cache, relatar)?;
    conferir(b, nova, cache, relatar)?;
    descartar(&[a, b]).map_err(|e| {
        format!(
            "Os arquivos foram para {}, mas não deu para mover A e B para a lixeira: {e}",
            nova.display()
        )
    })?;

    Ok(ResultadoUniao {
        nova: nova.to_string_lossy().into_owned(),
        de_a: todos_de_a.len(),
        de_b: somente_b.len(),
        renomeados: de_a.renomeados + de_b.renomeados,
    })
}

#[cfg(test)]
mod testes {
    use super::*;
    use std::cell::RefCell;

    fn pasta_temp(nome: &str) -> PathBuf {
        let p = std::env::temp_dir()
            .join(format!("arquivos_repetidos_{nome}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn escrever(raiz: &Path, rel: &str, conteudo: &str) {
        let p = raiz.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, conteudo).unwrap();
    }

    const SEM: Relator = &|_| {};

    /// "Lixeira" de teste: só registra o que seria descartado.
    fn registrar(reg: &RefCell<Vec<PathBuf>>, pastas: &[&Path]) -> Result<(), String> {
        reg.borrow_mut().extend(pastas.iter().map(|p| p.to_path_buf()));
        Ok(())
    }

    #[test]
    fn caminho_livre_numera_sem_sobrescrever() {
        let d = pasta_temp("livre");
        escrever(&d, "x.jpg", "1");
        escrever(&d, "x (2).jpg", "2");
        assert_eq!(caminho_livre(d.join("x.jpg")), d.join("x (3).jpg"));
        assert_eq!(caminho_livre(d.join("novo.txt")), d.join("novo.txt"));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn mesclar_move_o_que_falta_e_descarta_a_origem() {
        let raiz = pasta_temp("mesclar");
        let (a, b) = (raiz.join("A"), raiz.join("B"));
        escrever(&a, "igual.txt", "mesmo conteudo");
        escrever(&b, "outro_nome.txt", "mesmo conteudo"); // já existe em A (por conteúdo)
        escrever(&b, "sub/novo.txt", "so em B");
        escrever(&a, "nota.txt", "versao de A");
        escrever(&b, "nota.txt", "versao de B"); // mesmo nome, conteúdo diferente

        let reg = RefCell::new(Vec::new());
        let r = mesclar_com(&b, &a, None, SEM, &|ps| registrar(&reg, ps)).unwrap();
        assert_eq!((r.movidos, r.renomeados), (2, 1));
        assert_eq!(*reg.borrow(), vec![b.clone()]);
        assert_eq!(fs::read_to_string(a.join("sub/novo.txt")).unwrap(), "so em B");
        assert_eq!(fs::read_to_string(a.join("nota.txt")).unwrap(), "versao de A");
        assert_eq!(fs::read_to_string(a.join("nota (2).txt")).unwrap(), "versao de B");
        fs::remove_dir_all(raiz).unwrap();
    }

    #[test]
    fn unir_cria_pasta_nova_com_tudo_e_descarta_as_duas() {
        let raiz = pasta_temp("unir");
        let (a, b, nova) = (raiz.join("A"), raiz.join("B"), raiz.join("Unida"));
        escrever(&a, "fotos/1.jpg", "foto 1");
        escrever(&a, "doc.txt", "versao de A");
        escrever(&b, "fotos/um.jpg", "foto 1"); // mesmo conteúdo de A/fotos/1.jpg
        escrever(&b, "fotos/2.jpg", "foto 2"); // só em B
        escrever(&b, "doc.txt", "versao de B"); // mesmo nome, outro conteúdo

        let reg = RefCell::new(Vec::new());
        let r = unir_com(&a, &b, &nova, None, SEM, &|ps| registrar(&reg, ps)).unwrap();
        assert_eq!((r.de_a, r.de_b, r.renomeados), (2, 2, 1));
        assert_eq!(*reg.borrow(), vec![a.clone(), b.clone()]);
        assert_eq!(fs::read_to_string(nova.join("fotos/1.jpg")).unwrap(), "foto 1");
        assert_eq!(fs::read_to_string(nova.join("fotos/2.jpg")).unwrap(), "foto 2");
        assert_eq!(fs::read_to_string(nova.join("doc.txt")).unwrap(), "versao de A");
        assert_eq!(fs::read_to_string(nova.join("doc (2).txt")).unwrap(), "versao de B");
        assert!(!nova.join("fotos/um.jpg").exists()); // repetido não foi trazido
        fs::remove_dir_all(raiz).unwrap();
    }

    #[test]
    fn unir_recusa_destino_existente_ou_dentro_das_originais() {
        let raiz = pasta_temp("unir_recusa");
        escrever(&raiz, "A/x", "x");
        escrever(&raiz, "B/y", "y");
        escrever(&raiz, "Ja existe/z", "z");
        let (a, b) = (raiz.join("A"), raiz.join("B"));
        let nunca = |_: &[&Path]| -> Result<(), String> { panic!("não devia descartar") };
        assert!(unir_com(&a, &b, &raiz.join("Ja existe"), None, SEM, &nunca).is_err());
        assert!(unir_com(&a, &b, &a.join("Unida"), None, SEM, &nunca).is_err());
        assert!(unir_com(&a, &a, &raiz.join("Nova"), None, SEM, &nunca).is_err());
        assert!(!raiz.join("Nova").exists() && !a.join("Unida").exists());
        assert!(a.join("x").exists() && b.join("y").exists());
        fs::remove_dir_all(raiz).unwrap();
    }

    #[test]
    fn mesclar_recusa_pastas_aninhadas_ou_iguais() {
        let raiz = pasta_temp("mesclar_recusa");
        escrever(&raiz, "A/sub/x", "x");
        let nunca = |_: &[&Path]| -> Result<(), String> { panic!("não devia descartar") };
        assert!(mesclar_com(&raiz.join("A"), &raiz.join("A"), None, SEM, &nunca).is_err());
        assert!(mesclar_com(&raiz.join("A/sub"), &raiz.join("A"), None, SEM, &nunca).is_err());
        assert!(raiz.join("A/sub/x").exists());
        fs::remove_dir_all(raiz).unwrap();
    }
}
