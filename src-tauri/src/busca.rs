//! Busca de duplicados e comparação de pastas por conteúdo.
//!
//! Mesma estratégia do `encontrar_duplicados.py`:
//! 1. agrupa por tamanho (barato, só metadados);
//! 2. entre os candidatos, hash SHA-256 dos primeiros 8 KiB;
//! 3. só quem continua empatado recebe o hash do arquivo inteiro.
//!
//! Os hashes são calculados em paralelo (rayon) e reaproveitados do cache
//! SQLite (`cache.rs`) quando o arquivo não mudou desde a última análise.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::hash::Hash;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;

use rayon::prelude::*;
use serde::Serialize;
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::cache::{Cache, Tipo};
use crate::parecidas::IndicePastas;

const TAMANHO_BLOCO: usize = 1024 * 1024; // 1 MiB
const LEITURA_PARCIAL: usize = 8192; // filtro rápido

pub type Sha = [u8; 32];

/// Callback de progresso; precisa ser `Sync` porque é chamado de várias threads.
pub type Relator<'a> = &'a (dyn Fn(Progresso) + Sync);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progresso {
    /// "listando" | "parcial" | "completo"
    pub fase: &'static str,
    pub atual: usize,
    pub total: usize,
}

/// Como a análise usa o cache. `ler = false` recalcula tudo, mas ainda
/// grava os hashes novos (é o "analisar sem cache" da interface).
#[derive(Clone, Copy)]
pub struct UsoCache<'a> {
    pub cache: &'a Cache,
    pub ler: bool,
}

/// Quantos hashes vieram do cache e quantos precisaram ler o disco.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Contagem {
    pub do_cache: usize,
    pub calculados: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Grupo {
    pub hash: String,
    pub tamanho: u64,
    pub caminhos: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultadoDuplicados {
    pub total_arquivos: usize,
    pub grupos: Vec<Grupo>,
    pub espaco_recuperavel: u64,
    pub pastas: Vec<GrupoPastas>,
    pub hashes: Contagem,
    /// Índice para calcular pastas parecidas sob demanda (fica no Rust).
    #[serde(skip)]
    pub indice: IndicePastas,
}

/// Pastas com o mesmo conteúdo (todos os arquivos, incluindo subpastas).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrupoPastas {
    /// Tamanho de cada pasta (soma dos arquivos).
    pub tamanho: u64,
    /// Arquivos em cada pasta (contando subpastas).
    pub arquivos: usize,
    pub caminhos: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultadoComparacao {
    pub total_a: usize,
    pub total_b: usize,
    pub bytes_a: u64,
    pub bytes_b: u64,
    pub identicos_a: usize,
    pub identicos_b: usize,
    pub somente_a: Vec<String>,
    pub somente_b: Vec<String>,
    pub hashes: Contagem,
}

#[derive(Debug)]
pub struct Arquivo {
    pub caminho: PathBuf,
    pub tamanho: u64,
    /// `None` se o sistema não informar a data; nesse caso não usa o cache.
    pub mtime_ns: Option<i64>,
}

impl Arquivo {
    pub fn caminho_str(&self) -> String {
        self.caminho.to_string_lossy().into_owned()
    }
}

/// Lista arquivos regulares recursivamente, ignorando links simbólicos
/// e entradas sem permissão de leitura.
pub(crate) fn listar(raiz: &Path) -> Vec<Arquivo> {
    WalkDir::new(raiz)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .and_then(|d| i64::try_from(d.as_nanos()).ok());
            Some(Arquivo { caminho: e.into_path(), tamanho: meta.len(), mtime_ns })
        })
        .collect()
}

/// Lista a pasta e tira do cache o que foi apagado dela desde a última vez.
fn listar_e_podar(raiz: &Path, cache: Option<UsoCache>) -> Vec<Arquivo> {
    let arquivos = listar(raiz);
    if let Some(uso) = cache {
        uso.cache.podar(raiz, &arquivos);
    }
    arquivos
}

fn hash_arquivo(caminho: &Path, limite: Option<usize>) -> io::Result<Sha> {
    let mut f = File::open(caminho)?;
    let mut h = Sha256::new();
    match limite {
        Some(n) => {
            let mut buf = Vec::with_capacity(n);
            f.take(n as u64).read_to_end(&mut buf)?;
            h.update(&buf);
        }
        None => {
            let mut buf = vec![0u8; TAMANHO_BLOCO];
            loop {
                let lidos = f.read(&mut buf)?;
                if lidos == 0 {
                    break;
                }
                h.update(&buf[..lidos]);
            }
        }
    }
    Ok(h.finalize().into())
}

/// Calcula os hashes (consultando o cache antes) e devolve o resultado
/// alinhado com `arquivos` (`None` = não foi possível ler).
fn calcular_hashes(
    arquivos: &[&Arquivo],
    limite: Option<usize>,
    fase: &'static str,
    cache: Option<UsoCache>,
    contagem: &mut Contagem,
    relatar: Relator,
) -> Vec<Option<Sha>> {
    let tipo = if limite.is_some() { Tipo::Parcial } else { Tipo::Completo };
    let mut hashes = match cache {
        Some(uso) if uso.ler => uso.cache.buscar(arquivos, tipo),
        _ => vec![None; arquivos.len()],
    };

    let pendentes: Vec<usize> = (0..arquivos.len()).filter(|&i| hashes[i].is_none()).collect();
    contagem.do_cache += arquivos.len() - pendentes.len();
    contagem.calculados += pendentes.len();

    let total = pendentes.len();
    let feitos = AtomicUsize::new(0);
    relatar(Progresso { fase, atual: 0, total });
    let novos: Vec<Option<Sha>> = pendentes
        .par_iter()
        .map(|&i| {
            let r = hash_arquivo(&arquivos[i].caminho, limite).ok();
            let n = feitos.fetch_add(1, Ordering::Relaxed) + 1;
            // Hash completo pode demorar por arquivo: relata sempre.
            if limite.is_none() || n.is_multiple_of(50) || n == total {
                relatar(Progresso { fase, atual: n, total });
            }
            r
        })
        .collect();

    let mut para_gravar = Vec::with_capacity(novos.len());
    for (&i, h) in pendentes.iter().zip(novos) {
        hashes[i] = h;
        if let Some(h) = h {
            para_gravar.push((arquivos[i], h));
        }
    }
    if let Some(uso) = cache {
        uso.cache.gravar(&para_gravar, tipo);
    }
    hashes
}

fn agrupar<K: Eq + Hash, V>(itens: impl IntoIterator<Item = (K, V)>) -> HashMap<K, Vec<V>> {
    let mut mapa: HashMap<K, Vec<V>> = HashMap::new();
    for (k, v) in itens {
        mapa.entry(k).or_default().push(v);
    }
    mapa
}

fn hex(h: &Sha) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

fn caminhos_ordenados(arquivos: &[&Arquivo]) -> Vec<String> {
    let mut v: Vec<String> = arquivos.iter().map(|a| a.caminho_str()).collect();
    v.sort();
    v
}

/// Reagrupa `candidatos` por (tamanho, hash) e devolve só quem tem par.
fn filtrar_por_hash<'a>(
    candidatos: &[&'a Arquivo],
    limite: Option<usize>,
    fase: &'static str,
    cache: Option<UsoCache>,
    contagem: &mut Contagem,
    relatar: Relator,
) -> HashMap<(u64, Sha), Vec<&'a Arquivo>> {
    let hashes = calcular_hashes(candidatos, limite, fase, cache, contagem, relatar);
    let mut grupos = agrupar(
        candidatos
            .iter()
            .zip(hashes)
            .filter_map(|(&a, h)| Some(((a.tamanho, h?), a))),
    );
    grupos.retain(|_, v| v.len() > 1);
    grupos
}

pub fn encontrar_duplicados(
    raiz: &Path,
    cache: Option<UsoCache>,
    relatar: Relator,
) -> ResultadoDuplicados {
    relatar(Progresso { fase: "listando", atual: 0, total: 0 });
    let arquivos = listar_e_podar(raiz, cache);
    let total_arquivos = arquivos.len();
    let mut contagem = Contagem::default();

    // Arquivos vazios são todos "iguais" entre si: ignorados por serem ruído.
    let candidatos: Vec<&Arquivo> = agrupar(
        arquivos.iter().filter(|a| a.tamanho > 0).map(|a| (a.tamanho, a)),
    )
    .into_values()
    .filter(|v| v.len() > 1)
    .flatten()
    .collect();

    let candidatos: Vec<&Arquivo> = filtrar_por_hash(
        &candidatos,
        Some(LEITURA_PARCIAL),
        "parcial",
        cache,
        &mut contagem,
        relatar,
    )
    .into_values()
    .flatten()
    .collect();

    let mut grupos: Vec<Grupo> =
        filtrar_por_hash(&candidatos, None, "completo", cache, &mut contagem, relatar)
            .into_iter()
            .map(|((tamanho, h), v)| Grupo {
                hash: hex(&h),
                tamanho,
                caminhos: caminhos_ordenados(&v),
            })
            .collect();

    grupos.sort_by(|a, b| {
        b.tamanho
            .cmp(&a.tamanho)
            .then_with(|| a.caminhos.cmp(&b.caminhos))
    });

    let espaco_recuperavel = grupos
        .iter()
        .map(|g| g.tamanho * (g.caminhos.len() as u64 - 1))
        .sum();

    let pastas = encontrar_pastas_repetidas(raiz, &arquivos, &grupos);
    let indice = IndicePastas::montar(raiz, &arquivos, &grupos);

    ResultadoDuplicados {
        total_arquivos,
        grupos,
        espaco_recuperavel,
        pastas,
        hashes: contagem,
        indice,
    }
}

/// Encontra pastas com exatamente o mesmo conteúdo: o mesmo conjunto de
/// arquivos (comparados por conteúdo, ignorando nomes e a estrutura interna),
/// contando todas as subpastas.
///
/// Não lê o disco: uma pasta só pode ter cópia se TODOS os seus arquivos
/// tiverem cópia, e isso já está em `grupos`. Cada arquivo vira o índice do
/// seu grupo, e a "impressão digital" da pasta é a lista ordenada desses
/// índices. Pastas que contêm algum arquivo único são descartadas logo.
fn encontrar_pastas_repetidas(raiz: &Path, arquivos: &[Arquivo], grupos: &[Grupo]) -> Vec<GrupoPastas> {
    /// Arquivos vazios não entram nos grupos (são ruído), mas são todos iguais
    /// entre si: recebem um índice próprio.
    const VAZIO: u32 = u32::MAX;

    let grupo_do_arquivo: HashMap<&str, u32> = grupos
        .iter()
        .enumerate()
        .flat_map(|(i, g)| g.caminhos.iter().map(move |c| (c.as_str(), i as u32)))
        .collect();

    #[derive(Default)]
    struct Conteudo {
        ids: Vec<u32>,
        tamanho: u64,
    }
    let mut descartadas: HashSet<&Path> = HashSet::new();
    let mut pastas: HashMap<&Path, Conteudo> = HashMap::new();

    for a in arquivos {
        let id = if a.tamanho == 0 {
            Some(VAZIO)
        } else {
            grupo_do_arquivo.get(a.caminho_str().as_str()).copied()
        };
        // Sobe de pasta em pasta até a raiz (a raiz em si não entra).
        for pasta in a.caminho.ancestors().skip(1) {
            if pasta == raiz || !pasta.starts_with(raiz) {
                break;
            }
            match id {
                Some(_) if descartadas.contains(pasta) => {}
                Some(id) => {
                    let c = pastas.entry(pasta).or_default();
                    c.ids.push(id);
                    c.tamanho += a.tamanho;
                }
                None => {
                    // Arquivo sem cópia: nenhuma pasta acima dele pode ser repetida.
                    descartadas.insert(pasta);
                    pastas.remove(pasta);
                }
            }
        }
    }

    let mut por_conteudo: HashMap<Vec<u32>, (u64, Vec<&Path>)> = HashMap::new();
    for (pasta, mut c) in pastas {
        if c.tamanho == 0 {
            continue; // só arquivos vazios: não interessa
        }
        c.ids.sort_unstable();
        por_conteudo.entry(c.ids).or_insert((c.tamanho, Vec::new())).1.push(pasta);
    }

    let mut resultado: Vec<(usize, u64, Vec<&Path>)> = por_conteudo
        .into_iter()
        .filter_map(|(ids, (tamanho, mut membros))| {
            // Uma pasta que só contém uma subpasta tem o mesmo conteúdo que ela,
            // mas são os MESMOS arquivos, não cópias: fica só a mais externa.
            // (A ordem de `Path` põe a pasta antes das suas subpastas.)
            membros.sort();
            let mut externas: Vec<&Path> = Vec::with_capacity(membros.len());
            for m in membros {
                if !externas.iter().any(|e| m.starts_with(e)) {
                    externas.push(m);
                }
            }
            (externas.len() > 1).then_some((ids.len(), tamanho, externas))
        })
        .collect();

    // Se A e B são cópias, A/x e B/x também são: mostrar isso é redundante.
    // Um grupo é omitido quando a pasta-mãe de TODOS os membros já está em
    // algum grupo de pastas repetidas.
    let em_algum_grupo: HashSet<&Path> =
        resultado.iter().flat_map(|(_, _, m)| m.iter().copied()).collect();
    resultado.retain(|(_, _, membros)| {
        !membros
            .iter()
            .all(|m| m.parent().is_some_and(|p| em_algum_grupo.contains(p)))
    });

    let mut grupos_pastas: Vec<GrupoPastas> = resultado
        .into_iter()
        .map(|(arquivos, tamanho, membros)| GrupoPastas {
            tamanho,
            arquivos,
            caminhos: membros.iter().map(|m| m.to_string_lossy().into_owned()).collect(),
        })
        .collect();
    grupos_pastas.sort_by(|a, b| {
        b.tamanho
            .cmp(&a.tamanho)
            .then_with(|| a.caminhos.cmp(&b.caminhos))
    });
    grupos_pastas
}

/// Separa candidatos de A e B entre "conteúdo presente nos dois lados" e
/// "exclusivo de um lado", comparando por (tamanho, hash).
/// Retorna (comuns_a, comuns_b, so_a, so_b).
#[allow(clippy::type_complexity)]
fn separar<'a>(
    a: Vec<&'a Arquivo>,
    b: Vec<&'a Arquivo>,
    limite: Option<usize>,
    fase: &'static str,
    cache: Option<UsoCache>,
    contagem: &mut Contagem,
    relatar: Relator,
) -> (Vec<&'a Arquivo>, Vec<&'a Arquivo>, Vec<&'a Arquivo>, Vec<&'a Arquivo>) {
    let na = a.len();
    let mut todos = a;
    todos.extend(b);
    let hashes = calcular_hashes(&todos, limite, fase, cache, contagem, relatar);

    let chaves = |faixa: std::ops::Range<usize>| -> HashSet<(u64, Sha)> {
        faixa
            .filter_map(|i| Some((todos[i].tamanho, hashes[i]?)))
            .collect()
    };
    let chaves_a = chaves(0..na);
    let chaves_b = chaves(na..todos.len());

    let mut r = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (i, (&arq, h)) in todos.iter().zip(&hashes).enumerate() {
        let em_ambos = h.is_some_and(|h| {
            let k = (arq.tamanho, h);
            chaves_a.contains(&k) && chaves_b.contains(&k)
        });
        match (i < na, em_ambos) {
            (true, true) => r.0.push(arq),
            (false, true) => r.1.push(arq),
            (true, false) => r.2.push(arq), // ilegível também conta como exclusivo
            (false, false) => r.3.push(arq),
        }
    }
    r
}

pub fn comparar_pastas(
    pasta_a: &Path,
    pasta_b: &Path,
    cache: Option<UsoCache>,
    relatar: Relator,
) -> ResultadoComparacao {
    relatar(Progresso { fase: "listando", atual: 0, total: 0 });
    let arq_a = listar_e_podar(pasta_a, cache);
    let arq_b = listar_e_podar(pasta_b, cache);
    let mut contagem = Contagem::default();

    let tam_a: HashSet<u64> = arq_a.iter().map(|x| x.tamanho).collect();
    let tam_b: HashSet<u64> = arq_b.iter().map(|x| x.tamanho).collect();

    // Tamanho que só existe de um lado já é exclusivo, sem precisar de hash.
    let (cand_a, mut so_a): (Vec<&Arquivo>, Vec<&Arquivo>) =
        arq_a.iter().partition(|x| tam_b.contains(&x.tamanho));
    let (cand_b, mut so_b): (Vec<&Arquivo>, Vec<&Arquivo>) =
        arq_b.iter().partition(|x| tam_a.contains(&x.tamanho));

    let (cand_a, cand_b, sa, sb) = separar(
        cand_a,
        cand_b,
        Some(LEITURA_PARCIAL),
        "parcial",
        cache,
        &mut contagem,
        relatar,
    );
    so_a.extend(sa);
    so_b.extend(sb);

    let (iguais_a, iguais_b, sa, sb) =
        separar(cand_a, cand_b, None, "completo", cache, &mut contagem, relatar);
    so_a.extend(sa);
    so_b.extend(sb);

    ResultadoComparacao {
        total_a: arq_a.len(),
        total_b: arq_b.len(),
        bytes_a: arq_a.iter().map(|x| x.tamanho).sum(),
        bytes_b: arq_b.iter().map(|x| x.tamanho).sum(),
        identicos_a: iguais_a.len(),
        identicos_b: iguais_b.len(),
        somente_a: caminhos_ordenados(&so_a),
        somente_b: caminhos_ordenados(&so_b),
        hashes: contagem,
    }
}

#[cfg(test)]
mod testes {
    use super::*;
    use std::fs;
    use std::time::{Duration, SystemTime};

    fn pasta_temp(nome: &str) -> PathBuf {
        let p = std::env::temp_dir()
            .join(format!("arquivos_repetidos_{nome}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    const SEM_PROGRESSO: Relator = &|_| {};

    #[test]
    fn encontra_duplicados_por_conteudo() {
        let d = pasta_temp("dup");
        fs::create_dir_all(d.join("sub")).unwrap();
        fs::write(d.join("a.txt"), "conteudo igual").unwrap();
        fs::write(d.join("sub/b.txt"), "conteudo igual").unwrap();
        fs::write(d.join("c.txt"), "conteudo IGUAL").unwrap(); // mesmo tamanho, outro conteúdo
        fs::write(d.join("vazio1"), "").unwrap();
        fs::write(d.join("vazio2"), "").unwrap();
        // Mesmos 8 KiB iniciais, final diferente: só o hash completo separa.
        let mut grande = vec![7u8; 20_000];
        fs::write(d.join("g1"), &grande).unwrap();
        grande[19_999] = 8;
        fs::write(d.join("g2"), &grande).unwrap();

        let r = encontrar_duplicados(&d, None, SEM_PROGRESSO);
        assert_eq!(r.total_arquivos, 7);
        assert_eq!(r.grupos.len(), 1);
        assert_eq!(r.grupos[0].caminhos.len(), 2);
        assert!(r.grupos[0].caminhos[0].ends_with("a.txt"));
        assert_eq!(r.espaco_recuperavel, "conteudo igual".len() as u64);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn encontra_pastas_repetidas() {
        let d = pasta_temp("pastas");
        let escrever = |rel: &str, conteudo: &str| {
            let p = d.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, conteudo).unwrap();
        };
        // x e y: mesmo conteúdo, nomes diferentes, com subpastas.
        escrever("x/1.txt", "um");
        escrever("x/sub/2.txt", "dois");
        escrever("y/um.txt", "um");
        escrever("y/outra/dois.txt", "dois");
        // w tem "um" mas também um arquivo único: não é cópia de nada.
        escrever("w/1.txt", "um");
        escrever("w/unico.txt", "so aqui");
        // a/ só contém a/dentro/: a e a/dentro são os mesmos arquivos (não cópias);
        // a e b são cópias.
        escrever("a/dentro/f.bin", "conteudo de a e b");
        escrever("b/f.bin", "conteudo de a e b");

        let r = encontrar_duplicados(&d, None, SEM_PROGRESSO);
        let nomes: Vec<Vec<String>> = r
            .pastas
            .iter()
            .map(|g| {
                g.caminhos
                    .iter()
                    .map(|c| Path::new(c).strip_prefix(&d).unwrap().to_string_lossy().into_owned())
                    .collect()
            })
            .collect();
        // x/sub × y/outra é omitido: as pastas-mãe (x e y) já estão num grupo.
        assert_eq!(nomes, vec![vec!["a", "b"], vec!["x", "y"]]);
        assert_eq!(r.pastas[1].arquivos, 2);
        assert_eq!(r.pastas[1].tamanho, 2 + 4);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn compara_pastas() {
        let a = pasta_temp("cmp_a");
        let b = pasta_temp("cmp_b");
        fs::write(a.join("x"), "mesmo").unwrap();
        fs::write(b.join("outro_nome"), "mesmo").unwrap();
        fs::write(a.join("so_a"), "abc").unwrap();
        fs::write(b.join("so_b"), "xyz").unwrap(); // mesmo tamanho que so_a
        fs::write(b.join("so_b_grande"), "bem maior").unwrap();

        let r = comparar_pastas(&a, &b, None, SEM_PROGRESSO);
        assert_eq!((r.total_a, r.total_b), (2, 3));
        assert_eq!((r.identicos_a, r.identicos_b), (1, 1));
        assert_eq!(r.somente_a.len(), 1);
        assert_eq!(r.somente_b.len(), 2);
        fs::remove_dir_all(a).unwrap();
        fs::remove_dir_all(b).unwrap();
    }

    #[test]
    fn cache_reaproveita_e_invalida() {
        let d = pasta_temp("cache");
        fs::write(d.join("a"), "igual").unwrap();
        fs::write(d.join("b"), "igual").unwrap();
        fs::write(d.join("c"), "igual").unwrap();
        let cache = Cache::em_memoria().unwrap();
        let uso = Some(UsoCache { cache: &cache, ler: true });

        // 1ª análise: 3 parciais + 3 completos calculados.
        let r = encontrar_duplicados(&d, uso, SEM_PROGRESSO);
        assert_eq!((r.hashes.do_cache, r.hashes.calculados), (0, 6));
        assert_eq!(r.grupos[0].caminhos.len(), 3);

        // 2ª análise: tudo do cache, mesmo resultado.
        let r = encontrar_duplicados(&d, uso, SEM_PROGRESSO);
        assert_eq!((r.hashes.do_cache, r.hashes.calculados), (6, 0));
        assert_eq!(r.grupos[0].caminhos.len(), 3);

        // Muda o conteúdo de "c" mantendo o tamanho, com outro mtime:
        // o cache de "c" deve ser descartado e "c" sai do grupo.
        fs::write(d.join("c"), "IGUAL").unwrap();
        let f = fs::File::options().write(true).open(d.join("c")).unwrap();
        f.set_modified(SystemTime::now() + Duration::from_secs(60)).unwrap();
        drop(f);
        let r = encontrar_duplicados(&d, uso, SEM_PROGRESSO);
        assert_eq!(r.grupos[0].caminhos.len(), 2);
        assert_eq!(r.hashes.calculados, 1); // só o parcial de "c"

        // Arquivo apagado sai do cache (poda).
        fs::remove_file(d.join("c")).unwrap();
        encontrar_duplicados(&d, uso, SEM_PROGRESSO);
        assert_eq!(cache.info().unwrap().entradas, 2);

        // ler = false recalcula tudo.
        let sem = Some(UsoCache { cache: &cache, ler: false });
        let r = encontrar_duplicados(&d, sem, SEM_PROGRESSO);
        assert_eq!(r.hashes.do_cache, 0);
        fs::remove_dir_all(d).unwrap();
    }
}
