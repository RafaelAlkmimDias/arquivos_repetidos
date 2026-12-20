//! Pastas possivelmente repetidas: pares de pastas com conteúdo parecido,
//! mas não idêntico (as idênticas ficam em `busca::encontrar_pastas_repetidas`).
//!
//! Similaridade = arquivos em comum ÷ arquivos distintos dos dois lados
//! (índice de Jaccard sobre multiconjuntos). Arquivos são comparados pelo
//! conteúdo, ignorando nomes, e as subpastas contam.
//! Ex.: A com 100 arquivos, B com 98, 95 em comum → 95 ÷ (100 + 98 − 95) = 92%.
//!
//! Também detecta pastas "contidas": todo o conteúdo de A existe em B, mesmo
//! que B seja bem maior (ex.: A com 10 arquivos, B com 100, os 10 de A em B).
//!
//! O índice é montado uma vez por análise, a partir dos grupos de duplicados
//! (sem ler o disco). Depois disso, `pares` pode ser chamado com qualquer
//! limite de similaridade, e roda só em memória.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::busca::{Arquivo, Grupo};

/// Arquivos vazios não entram nos grupos de duplicados, mas são iguais entre si.
const VAZIO: u32 = u32::MAX;
/// Limite de pares devolvidos à interface (os mais parecidos primeiro).
const MAX_PARES: usize = 2000;

#[derive(Debug)]
struct InfoPasta {
    caminho: PathBuf,
    /// Arquivos na pasta, contando subpastas (inclusive os sem cópia).
    arquivos: u32,
    tamanho: u64,
    /// (conteúdo, quantas vezes aparece), ordenado. Só conteúdos que têm cópia
    /// em algum lugar: arquivos únicos não podem ser "em comum" com nada.
    ids: Vec<(u32, u32)>,
    /// Índice da pasta-mãe (ou de quem a representa), se não for a raiz.
    pai: Option<u32>,
    /// Todo arquivo dela tem cópia em algum lugar (condição para estar contida).
    todos_com_copia: bool,
}

#[derive(Debug, Default)]
pub struct IndicePastas {
    pastas: Vec<InfoPasta>,
    /// conteúdo → [(pasta, quantas vezes)]: só compara pastas que têm algo em comum.
    postagens: HashMap<u32, Vec<(u32, u32)>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PastaDoPar {
    pub caminho: String,
    pub arquivos: u32,
    pub tamanho: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParParecido {
    /// De 0 a 1.
    pub similaridade: f64,
    pub em_comum: u32,
    pub a: PastaDoPar,
    pub b: PastaDoPar,
    /// Todo o conteúdo de A existe em B.
    pub a_em_b: bool,
    /// Todo o conteúdo de B existe em A.
    pub b_em_a: bool,
}

/// Todo o conteúdo de `contida` existe em `contem`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParContido {
    pub contida: PastaDoPar,
    pub contem: PastaDoPar,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultadoContidas {
    pub pares: Vec<ParContido>,
    /// Total encontrado; pode ser maior que `pares.len()` (limite MAX_PARES).
    pub total: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultadoParecidas {
    pub pares: Vec<ParParecido>,
    /// Total encontrado; pode ser maior que `pares.len()` (limite MAX_PARES).
    pub total: usize,
}

#[derive(Default)]
struct Acumulado<'a> {
    arquivos: u32,
    tamanho: u64,
    ids: HashMap<u32, u32>,
    arquivos_diretos: u32,
    filhas: HashSet<&'a Path>,
}

impl IndicePastas {
    pub fn montar(raiz: &Path, arquivos: &[Arquivo], grupos: &[Grupo]) -> Self {
        let grupo_do_arquivo: HashMap<&str, u32> = grupos
            .iter()
            .enumerate()
            .flat_map(|(i, g)| g.caminhos.iter().map(move |c| (c.as_str(), i as u32)))
            .collect();

        // Soma cada arquivo em todas as pastas acima dele (até a raiz, sem ela).
        let mut acumulado: HashMap<&Path, Acumulado> = HashMap::new();
        for a in arquivos {
            let id = if a.tamanho == 0 {
                Some(VAZIO)
            } else {
                grupo_do_arquivo.get(a.caminho_str().as_str()).copied()
            };
            let mut filha: Option<&Path> = None;
            for (nivel, pasta) in a.caminho.ancestors().skip(1).enumerate() {
                if pasta == raiz || !pasta.starts_with(raiz) {
                    break;
                }
                let e = acumulado.entry(pasta).or_default();
                e.arquivos += 1;
                e.tamanho += a.tamanho;
                if let Some(id) = id {
                    *e.ids.entry(id).or_default() += 1;
                }
                if nivel == 0 {
                    e.arquivos_diretos += 1;
                }
                if let Some(f) = filha {
                    e.filhas.insert(f);
                }
                filha = Some(pasta);
            }
        }

        // Ordem de `Path`: a mãe vem antes das filhas.
        let mut caminhos: Vec<&Path> = acumulado.keys().copied().collect();
        caminhos.sort();

        let mut pastas: Vec<InfoPasta> = Vec::new();
        // Inclui pastas "de passagem", apontando para quem as representa.
        let mut indice_de: HashMap<&Path, u32> = HashMap::new();
        for c in caminhos {
            let pai = c.parent().and_then(|p| indice_de.get(p).copied());
            // Se a mãe não tem arquivos próprios e só tem esta filha, as duas
            // têm exatamente os mesmos arquivos: a mãe representa a filha.
            let de_passagem = c
                .parent()
                .and_then(|p| acumulado.get(p))
                .is_some_and(|m| m.arquivos_diretos == 0 && m.filhas.len() == 1);
            if de_passagem {
                if let Some(rep) = pai {
                    indice_de.insert(c, rep);
                }
                continue;
            }
            let e = &acumulado[c];
            let mut ids: Vec<(u32, u32)> = e.ids.iter().map(|(&k, &v)| (k, v)).collect();
            ids.sort_unstable();
            let com_copia: u32 = ids.iter().map(|&(_, n)| n).sum();
            indice_de.insert(c, pastas.len() as u32);
            pastas.push(InfoPasta {
                caminho: c.to_path_buf(),
                arquivos: e.arquivos,
                tamanho: e.tamanho,
                ids,
                pai,
                todos_com_copia: com_copia == e.arquivos,
            });
        }

        let mut postagens: HashMap<u32, Vec<(u32, u32)>> = HashMap::new();
        for (i, p) in pastas.iter().enumerate() {
            for &(id, n) in &p.ids {
                postagens.entry(id).or_default().push((i as u32, n));
            }
        }

        Self { pastas, postagens }
    }

    /// Visita cada par de pastas (a < b) que compartilha algum conteúdo,
    /// passando (a, b, arquivos em comum, conteúdos distintos em comum).
    /// Só olha as pastas que têm algo em comum (via `postagens`), e pula pasta ×
    /// subpasta: elas compartilham os MESMOS arquivos, não cópias.
    fn intersecoes(&self, mut visitar: impl FnMut(u32, u32, u32, u32)) {
        let mut em_comum: HashMap<u32, (u32, u32)> = HashMap::new();
        for (ia, a) in self.pastas.iter().enumerate() {
            em_comum.clear();
            for &(id, na) in &a.ids {
                for &(ib, nb) in &self.postagens[&id] {
                    if ib as usize > ia {
                        let e = em_comum.entry(ib).or_default();
                        e.0 += na.min(nb);
                        e.1 += 1;
                    }
                }
            }
            for (&ib, &(comum, distintos)) in &em_comum {
                let b = &self.pastas[ib as usize];
                if b.caminho.starts_with(&a.caminho) || a.caminho.starts_with(&b.caminho) {
                    continue;
                }
                visitar(ia as u32, ib, comum, distintos);
            }
        }
    }

    /// Todo o conteúdo da pasta `i` está na outra pasta do par?
    fn contida(&self, i: u32, distintos_em_comum: u32) -> bool {
        let p = &self.pastas[i as usize];
        p.tamanho > 0 && p.todos_com_copia && distintos_em_comum as usize == p.ids.len()
    }

    fn pasta_do_par(&self, i: u32) -> PastaDoPar {
        let p = &self.pastas[i as usize];
        PastaDoPar {
            caminho: p.caminho.to_string_lossy().into_owned(),
            arquivos: p.arquivos,
            tamanho: p.tamanho,
        }
    }

    /// Pares com similaridade ≥ `minimo` (0 a 1), sem os idênticos.
    pub fn pares(&self, minimo: f64) -> ResultadoParecidas {
        let minimo = minimo.clamp(0.01, 1.0);

        // 1. Pares que passam do limite: (a, b, em comum, similaridade, a ⊆ b, b ⊆ a).
        let mut candidatos: Vec<(u32, u32, u32, f64, bool, bool)> = Vec::new();
        self.intersecoes(|a, b, comum, distintos| {
            let (pa, pb) = (&self.pastas[a as usize], &self.pastas[b as usize]);
            let similaridade = comum as f64 / (pa.arquivos + pb.arquivos - comum) as f64;
            if similaridade + 1e-9 >= minimo {
                let a_em_b = self.contida(a, distintos);
                let b_em_a = self.contida(b, distintos);
                candidatos.push((a, b, comum, similaridade, a_em_b, b_em_a));
            }
        });

        // 2. Se A e B são parecidas, A/x e B/x provavelmente também são:
        //    omite o par quando as pastas-mãe já formam um par.
        let chave = |x: u32, y: u32| (x.min(y), x.max(y));
        let relacionados: HashSet<(u32, u32)> =
            candidatos.iter().map(|&(a, b, ..)| chave(a, b)).collect();
        let mut pares: Vec<(u32, u32, u32, f64, bool, bool)> = candidatos
            .into_iter()
            .filter(|&(a, b, comum, ..)| {
                let (pa, pb) = (&self.pastas[a as usize], &self.pastas[b as usize]);
                let identicas = comum == pa.arquivos && comum == pb.arquivos;
                let maes_formam_par = matches!(
                    (pa.pai, pb.pai),
                    (Some(x), Some(y)) if x != y && relacionados.contains(&chave(x, y))
                );
                !identicas && !maes_formam_par
            })
            .collect();

        let tamanho = |i: u32| self.pastas[i as usize].tamanho;
        pares.sort_by(|x, y| {
            y.3.total_cmp(&x.3)
                .then_with(|| tamanho(y.0).max(tamanho(y.1)).cmp(&tamanho(x.0).max(tamanho(x.1))))
        });
        let total = pares.len();
        pares.truncate(MAX_PARES);

        ResultadoParecidas {
            pares: pares
                .into_iter()
                .map(|(a, b, comum, similaridade, a_em_b, b_em_a)| {
                    // Lado A = o de caminho menor, para a ordem ser estável.
                    let (a, b, a_em_b, b_em_a) =
                        if self.pastas[a as usize].caminho <= self.pastas[b as usize].caminho {
                            (a, b, a_em_b, b_em_a)
                        } else {
                            (b, a, b_em_a, a_em_b)
                        };
                    ParParecido {
                        similaridade,
                        em_comum: comum,
                        a: self.pasta_do_par(a),
                        b: self.pasta_do_par(b),
                        a_em_b,
                        b_em_a,
                    }
                })
                .collect(),
            total,
        }
    }

    /// Pastas cujo conteúdo inteiro existe em outra pasta (sem as idênticas).
    ///
    /// Para não repetir a mesma informação várias vezes:
    /// - se A está em B, as subpastas de A também estão: fica só A (a mais externa);
    /// - se A está em B, também está nas pastas acima de B: fica só B (a mais específica);
    /// - se a mãe de A está na mãe de B, A em B é consequência: omitido.
    pub fn contidas(&self) -> ResultadoContidas {
        // (contida, contém) → são idênticas?
        let mut todas: HashMap<(u32, u32), bool> = HashMap::new();
        self.intersecoes(|a, b, comum, distintos| {
            let (pa, pb) = (&self.pastas[a as usize], &self.pastas[b as usize]);
            let identicas = comum == pa.arquivos && comum == pb.arquivos;
            if self.contida(a, distintos) {
                todas.insert((a, b), identicas);
            }
            if self.contida(b, distintos) {
                todas.insert((b, a), identicas);
            }
        });

        let pai = |i: u32| self.pastas[i as usize].pai;
        // Contêineres que não são os mais específicos: a mãe de quem também contém.
        let nao_minimos: HashSet<(u32, u32)> = todas
            .keys()
            .filter_map(|&(a, c)| pai(c).map(|pc| (a, pc)))
            .collect();

        let mut pares: Vec<(u32, u32)> = todas
            .iter()
            .filter(|&(&(a, c), &identicas)| {
                let mae_contida = pai(a).is_some_and(|pa| todas.contains_key(&(pa, c)));
                let maes_contidas = matches!(
                    (pai(a), pai(c)),
                    (Some(pa), Some(pc)) if pa != pc && todas.contains_key(&(pa, pc))
                );
                !identicas && !mae_contida && !maes_contidas && !nao_minimos.contains(&(a, c))
            })
            .map(|(&par, _)| par)
            .collect();

        let tamanho = |i: u32| self.pastas[i as usize].tamanho;
        pares.sort_by(|x, y| {
            tamanho(y.0)
                .cmp(&tamanho(x.0))
                .then_with(|| self.pastas[x.0 as usize].caminho.cmp(&self.pastas[y.0 as usize].caminho))
                .then_with(|| self.pastas[x.1 as usize].caminho.cmp(&self.pastas[y.1 as usize].caminho))
        });
        let total = pares.len();
        pares.truncate(MAX_PARES);

        ResultadoContidas {
            pares: pares
                .into_iter()
                .map(|(a, c)| ParContido { contida: self.pasta_do_par(a), contem: self.pasta_do_par(c) })
                .collect(),
            total,
        }
    }
}

#[cfg(test)]
mod testes {
    use crate::busca::encontrar_duplicados;
    use std::fs;
    use std::path::{Path, PathBuf};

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

    /// Pares como (a, b, % arredondado), com caminhos relativos à raiz.
    fn pares(raiz: &Path, minimo: f64) -> Vec<(String, String, u32)> {
        let r = encontrar_duplicados(raiz, None, &|_| {});
        let rel = |c: &str| Path::new(c).strip_prefix(raiz).unwrap().to_string_lossy().into_owned();
        r.indice
            .pares(minimo)
            .pares
            .iter()
            .map(|p| (rel(&p.a.caminho), rel(&p.b.caminho), (p.similaridade * 100.0).round() as u32))
            .collect()
    }

    #[test]
    fn similaridade_e_limite() {
        let d = pasta_temp("parecidas");
        for i in 0..10 {
            escrever(&d, &format!("p/f{i}"), &format!("conteudo {i}"));
            escrever(&d, &format!("r/g{i}"), &format!("conteudo {i}")); // nomes diferentes
            if i < 9 {
                escrever(&d, &format!("q/h{i}"), &format!("conteudo {i}"));
            }
        }
        escrever(&d, "q/extra", "so em q");
        escrever(&d, "r/extra", "so em r");
        // p×r: 10 em comum de 11 → 91%; p×q: 9 de 11 → 82%; q×r: 9 de 12 → 75%.
        assert_eq!(pares(&d, 0.90), vec![("p".into(), "r".into(), 91)]);
        assert_eq!(
            pares(&d, 0.80),
            vec![("p".into(), "r".into(), 91), ("p".into(), "q".into(), 82)]
        );
        fs::remove_dir_all(d).unwrap();
    }

    /// Contidas como (contida, contém), com caminhos relativos à raiz.
    fn contidas(raiz: &Path) -> Vec<(String, String)> {
        let r = encontrar_duplicados(raiz, None, &|_| {});
        let rel = |c: &str| Path::new(c).strip_prefix(raiz).unwrap().to_string_lossy().into_owned();
        r.indice
            .contidas()
            .pares
            .iter()
            .map(|p| (rel(&p.contida.caminho), rel(&p.contem.caminho)))
            .collect()
    }

    #[test]
    fn pasta_pequena_toda_dentro_de_uma_grande() {
        let d = pasta_temp("contidas");
        // A: 6 arquivos (um numa subpasta), todos dentro de G/B, que tem 30.
        for i in 0..5 {
            escrever(&d, &format!("A/a{i}"), &format!("c{i}"));
        }
        escrever(&d, "A/s/x", "c5");
        for i in 0..30 {
            escrever(&d, &format!("G/B/b{i}"), &format!("c{i}"));
        }
        escrever(&d, "G/extra", "so em G");
        // P ⊆ Q. A2 ⊆ Q/B2 também, mas é consequência de as mães (P e Q) já formarem par.
        escrever(&d, "P/A2/f", "p1");
        escrever(&d, "P/g", "p2");
        escrever(&d, "Q/B2/f", "p1");
        escrever(&d, "Q/g", "p2");
        escrever(&d, "Q/h", "so em Q");
        // Idênticas não entram (ficam na visão Pastas).
        escrever(&d, "I1/z", "identico");
        escrever(&d, "I2/z", "identico");

        // A ⊆ G/B (não G, que está acima; não A/s, que é subpasta de A).
        // P ⊆ Q (não P/A2 ⊆ Q/B2, consequência das mães).
        assert_eq!(
            contidas(&d),
            vec![("A".into(), "G/B".into()), ("P".into(), "Q".into())]
        );

        // Com 6 de 30, a similaridade é só 20%: a % não mostraria isso.
        let r = encontrar_duplicados(&d, None, &|_| {});
        let par = r.indice.pares(0.15).pares.into_iter().find(|p| p.a.caminho.ends_with("/A")).unwrap();
        assert!(par.a_em_b && !par.b_em_a);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn omite_identicas_subpastas_redundantes_e_aninhadas() {
        let d = pasta_temp("parecidas2");
        // X e Y parecidas; X/k e Y/k também, mas são redundantes (mães já são par).
        escrever(&d, "X/x0", "x0");
        escrever(&d, "Y/y0", "x0");
        for i in 0..10 {
            escrever(&d, &format!("X/k/f{i}"), &format!("c{i}"));
            if i < 9 {
                escrever(&d, &format!("Y/k/f{i}"), &format!("c{i}"));
            }
        }
        escrever(&d, "Y/k/z", "so em Y");
        // I1 e I2 idênticas: ficam só na lista de pastas repetidas, não aqui.
        escrever(&d, "I1/a", "identico");
        escrever(&d, "I2/b", "identico");
        // X × Y: 10 em comum, 11 + 11 − 10 = 12 → 83%. X/k × Y/k (82%) é omitido.
        // (X × Y/k e X/k × Y dão 75%, abaixo do limite.)
        assert_eq!(pares(&d, 0.8), vec![("X".into(), "Y".into(), 83)]);
        fs::remove_dir_all(d).unwrap();
    }
}
