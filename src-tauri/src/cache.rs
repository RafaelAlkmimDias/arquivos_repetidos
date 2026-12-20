//! Cache persistente de hashes em SQLite.
//!
//! Chave: caminho do arquivo. Uma entrada só é válida se o tamanho e a data de
//! modificação (mtime, em nanossegundos) continuam iguais aos gravados; caso
//! contrário o hash é recalculado e a entrada sobrescrita.
//!
//! O cache é uma otimização: qualquer erro nele é registrado no stderr e a
//! análise segue calculando os hashes normalmente.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::busca::{Arquivo, Sha};

/// Qual dos dois hashes está sendo lido ou gravado.
#[derive(Debug, Clone, Copy)]
pub enum Tipo {
    /// Primeiros 8 KiB.
    Parcial,
    /// Arquivo inteiro.
    Completo,
}

impl Tipo {
    fn coluna(self) -> &'static str {
        match self {
            Tipo::Parcial => "parcial",
            Tipo::Completo => "completo",
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InfoCache {
    pub entradas: u64,
    pub caminho: String,
}

/// `Connection` não é `Sync`; o `Mutex` permite compartilhar o cache como
/// estado do Tauri. O acesso é sempre em lote (uma leitura e uma transação de
/// escrita por fase), então a disputa pelo lock é desprezível.
pub struct Cache {
    conn: Mutex<Connection>,
    caminho: String,
}

fn avisar<T>(r: rusqlite::Result<T>, contexto: &str) -> Option<T> {
    r.map_err(|e| eprintln!("cache ({contexto}): {e}")).ok()
}

impl Cache {
    pub fn abrir(caminho: &Path) -> rusqlite::Result<Self> {
        Self::iniciar(Connection::open(caminho)?, caminho.to_string_lossy().into_owned())
    }

    /// Cache temporário (testes, ou plano B se o arquivo não puder ser aberto).
    pub fn em_memoria() -> rusqlite::Result<Self> {
        Self::iniciar(Connection::open_in_memory()?, "(em memória)".into())
    }

    fn iniciar(conn: Connection, caminho: String) -> rusqlite::Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS hashes (
                 caminho  TEXT PRIMARY KEY,
                 tamanho  INTEGER NOT NULL,
                 mtime_ns INTEGER NOT NULL,
                 parcial  BLOB,
                 completo BLOB
             );",
        )?;
        Ok(Self { conn: Mutex::new(conn), caminho })
    }

    fn conexao(&self) -> std::sync::MutexGuard<'_, Connection> {
        // Um pânico com o lock seguro não deixa a conexão inconsistente.
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hashes válidos do cache, alinhados com `arquivos` (`None` = calcular).
    pub fn buscar(&self, arquivos: &[&Arquivo], tipo: Tipo) -> Vec<Option<Sha>> {
        let conn = self.conexao();
        let sql = format!(
            "SELECT {} FROM hashes WHERE caminho = ?1 AND tamanho = ?2 AND mtime_ns = ?3",
            tipo.coluna()
        );
        let Some(mut stmt) = avisar(conn.prepare_cached(&sql), "preparar leitura") else {
            return vec![None; arquivos.len()];
        };
        arquivos
            .iter()
            .map(|a| {
                let mtime = a.mtime_ns?;
                let blob: Option<Vec<u8>> = stmt
                    .query_row(params![a.caminho_str(), a.tamanho as i64, mtime], |r| r.get(0))
                    .optional()
                    .ok()
                    .flatten()?;
                blob?.try_into().ok()
            })
            .collect()
    }

    /// Grava hashes recém-calculados numa única transação.
    pub fn gravar(&self, itens: &[(&Arquivo, Sha)], tipo: Tipo) {
        if itens.is_empty() {
            return;
        }
        let col = tipo.coluna();
        // Se tamanho/mtime mudaram, o outro hash da linha ficou obsoleto e é
        // descartado; se não mudaram, ele é preservado. (No SET do UPSERT, os
        // nomes sem prefixo referem-se aos valores ANTIGOS da linha.)
        let outra = match tipo {
            Tipo::Parcial => Tipo::Completo.coluna(),
            Tipo::Completo => Tipo::Parcial.coluna(),
        };
        let sql = format!(
            "INSERT INTO hashes (caminho, tamanho, mtime_ns, {col}) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(caminho) DO UPDATE SET
                 {outra} = CASE WHEN tamanho = excluded.tamanho AND mtime_ns = excluded.mtime_ns
                                THEN {outra} ELSE NULL END,
                 {col}    = excluded.{col},
                 tamanho  = excluded.tamanho,
                 mtime_ns = excluded.mtime_ns"
        );
        let mut conn = self.conexao();
        let Some(tx) = avisar(conn.transaction(), "abrir transação") else { return };
        {
            let Some(mut stmt) = avisar(tx.prepare_cached(&sql), "preparar escrita") else {
                return;
            };
            for (a, h) in itens {
                let Some(mtime) = a.mtime_ns else { continue };
                avisar(
                    stmt.execute(params![a.caminho_str(), a.tamanho as i64, mtime, &h[..]]),
                    "gravar",
                );
            }
        }
        avisar(tx.commit(), "commit");
    }

    /// Remove do cache os arquivos que estavam dentro de `raiz` e não existem mais.
    pub fn podar(&self, raiz: &Path, presentes: &[Arquivo]) {
        let mut prefixo = raiz.to_string_lossy().into_owned();
        if !prefixo.ends_with(std::path::MAIN_SEPARATOR) {
            prefixo.push(std::path::MAIN_SEPARATOR);
        }
        let presentes: HashSet<String> = presentes.iter().map(|a| a.caminho_str()).collect();

        let mut conn = self.conexao();
        let Some(tx) = avisar(conn.transaction(), "abrir transação") else { return };
        let antigos: Vec<String> = {
            let Some(mut stmt) = avisar(
                tx.prepare("SELECT caminho FROM hashes WHERE substr(caminho, 1, ?2) = ?1"),
                "preparar poda",
            ) else {
                return;
            };
            let linhas = stmt.query_map(
                params![prefixo, prefixo.chars().count() as i64],
                |r| r.get::<_, String>(0),
            );
            let Some(linhas) = avisar(linhas, "listar poda") else { return };
            let antigos: Vec<String> = linhas.filter_map(Result::ok).collect();
            antigos
        };
        for c in antigos.iter().filter(|c| !presentes.contains(*c)) {
            avisar(tx.execute("DELETE FROM hashes WHERE caminho = ?1", [c]), "podar");
        }
        avisar(tx.commit(), "commit poda");
    }

    /// Arquivos movidos (mesmo conteúdo, tamanho e data): o hash acompanha o
    /// novo caminho, para a próxima comparação não precisar reler o arquivo.
    pub fn renomear(&self, pares: &[(String, String)]) {
        if pares.is_empty() {
            return;
        }
        let mut conn = self.conexao();
        let Some(tx) = avisar(conn.transaction(), "abrir transação") else { return };
        for (de, para) in pares {
            // Entrada velha no caminho novo (arquivo que já não existia) sai antes.
            avisar(tx.execute("DELETE FROM hashes WHERE caminho = ?1", [para]), "renomear");
            avisar(
                tx.execute("UPDATE hashes SET caminho = ?2 WHERE caminho = ?1", [de, para]),
                "renomear",
            );
        }
        avisar(tx.commit(), "commit renomear");
    }

    pub fn limpar(&self) -> rusqlite::Result<()> {
        let conn = self.conexao();
        conn.execute("DELETE FROM hashes", [])?;
        conn.execute_batch("VACUUM")?;
        Ok(())
    }

    pub fn info(&self) -> rusqlite::Result<InfoCache> {
        let entradas: i64 =
            self.conexao().query_row("SELECT COUNT(*) FROM hashes", [], |r| r.get(0))?;
        Ok(InfoCache { entradas: entradas as u64, caminho: self.caminho.clone() })
    }
}
