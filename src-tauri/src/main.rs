// Esconde o console extra no Windows em builds de release.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod busca;
mod cache;
mod mesclar;
mod parecidas;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tauri::{AppHandle, Emitter, Manager, State};

use busca::UsoCache;
use cache::Cache;
use parecidas::IndicePastas;

type CacheApp = Arc<Cache>;
/// Índice de pastas da última análise (para recalcular as parecidas sem reler o disco).
type IndiceApp = Arc<Mutex<IndicePastas>>;

fn pasta_valida(pasta: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(pasta);
    if p.is_dir() {
        Ok(p)
    } else {
        Err(format!("'{pasta}' não é uma pasta válida"))
    }
}

/// Emite o evento "progresso" para o frontend.
fn emissor(app: &AppHandle) -> impl Fn(busca::Progresso) + Sync + '_ {
    move |p| {
        let _ = app.emit("progresso", p);
    }
}

// Comandos `async` + `spawn_blocking`: o trabalho pesado de disco roda fora
// da thread principal, então a janela não trava durante a análise.

#[tauri::command]
async fn buscar_duplicados(
    app: AppHandle,
    cache: State<'_, CacheApp>,
    indice: State<'_, IndiceApp>,
    pasta: String,
    usar_cache: bool,
) -> Result<busca::ResultadoDuplicados, String> {
    let raiz = pasta_valida(&pasta)?;
    let cache = Arc::clone(&cache);
    let indice = Arc::clone(&indice);
    tauri::async_runtime::spawn_blocking(move || {
        let uso = UsoCache { cache: &cache, ler: usar_cache };
        let mut r = busca::encontrar_duplicados(&raiz, Some(uso), &emissor(&app));
        *indice.lock().unwrap_or_else(|e| e.into_inner()) = std::mem::take(&mut r.indice);
        r
    })
    .await
    .map_err(|e| e.to_string())
}

/// Pastas cujo conteúdo inteiro existe em outra (sobre a última análise).
#[tauri::command]
async fn pastas_contidas(
    indice: State<'_, IndiceApp>,
) -> Result<parecidas::ResultadoContidas, String> {
    let indice = Arc::clone(&indice);
    tauri::async_runtime::spawn_blocking(move || {
        indice.lock().unwrap_or_else(|e| e.into_inner()).contidas()
    })
    .await
    .map_err(|e| e.to_string())
}

/// Pares de pastas com similaridade ≥ `minimo` (em %, de 1 a 100), calculados
/// sobre a última análise, só em memória.
#[tauri::command]
async fn pastas_parecidas(
    indice: State<'_, IndiceApp>,
    minimo: f64,
) -> Result<parecidas::ResultadoParecidas, String> {
    if !(minimo > 0.0 && minimo <= 100.0) {
        return Err(format!("similaridade mínima inválida: {minimo}% (use de 1 a 100)"));
    }
    let indice = Arc::clone(&indice);
    tauri::async_runtime::spawn_blocking(move || {
        indice.lock().unwrap_or_else(|e| e.into_inner()).pares(minimo / 100.0)
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn comparar_pastas(
    app: AppHandle,
    cache: State<'_, CacheApp>,
    pasta_a: String,
    pasta_b: String,
    usar_cache: bool,
) -> Result<busca::ResultadoComparacao, String> {
    let a = pasta_valida(&pasta_a)?;
    let b = pasta_valida(&pasta_b)?;
    let cache = Arc::clone(&cache);
    tauri::async_runtime::spawn_blocking(move || {
        let uso = UsoCache { cache: &cache, ler: usar_cache };
        busca::comparar_pastas(&a, &b, Some(uso), &emissor(&app))
    })
    .await
    .map_err(|e| e.to_string())
}

/// Move para `destino` o que só existe em `origem` e manda `origem` para a
/// lixeira (só depois de conferir que todo o conteúdo dela está no destino).
#[tauri::command]
async fn mesclar_pastas(
    app: AppHandle,
    cache: State<'_, CacheApp>,
    origem: String,
    destino: String,
    usar_cache: bool,
) -> Result<mesclar::ResultadoMesclagem, String> {
    let o = pasta_valida(&origem)?;
    let d = pasta_valida(&destino)?;
    let cache = Arc::clone(&cache);
    tauri::async_runtime::spawn_blocking(move || {
        let uso = UsoCache { cache: &cache, ler: usar_cache };
        mesclar::mesclar(&o, &d, Some(uso), &emissor(&app))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Cria `nova` com tudo de A e o que só existe em B, e manda A e B para a
/// lixeira (só depois de conferir que o conteúdo das duas está na nova pasta).
#[tauri::command]
async fn unir_pastas(
    app: AppHandle,
    cache: State<'_, CacheApp>,
    pasta_a: String,
    pasta_b: String,
    nova: String,
    usar_cache: bool,
) -> Result<mesclar::ResultadoUniao, String> {
    let a = pasta_valida(&pasta_a)?;
    let b = pasta_valida(&pasta_b)?;
    let nova = PathBuf::from(nova);
    let cache = Arc::clone(&cache);
    tauri::async_runtime::spawn_blocking(move || {
        let uso = UsoCache { cache: &cache, ler: usar_cache };
        mesclar::unir(&a, &b, &nova, Some(uso), &emissor(&app))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Move para a lixeira do sistema (recuperável), nunca apaga direto.
#[tauri::command]
async fn mover_para_lixeira(caminhos: Vec<String>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || trash::delete_all(&caminhos))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn info_cache(cache: State<'_, CacheApp>) -> Result<cache::InfoCache, String> {
    cache.info().map_err(|e| e.to_string())
}

#[tauri::command]
async fn limpar_cache(cache: State<'_, CacheApp>) -> Result<(), String> {
    let cache = Arc::clone(&cache);
    tauri::async_runtime::spawn_blocking(move || cache.limpar())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// Abre `~/.local/share/<identifier>/cache.sqlite` (no Linux). Se falhar,
/// segue com um cache em memória, que vale só até fechar o app.
fn abrir_cache(app: &tauri::App) -> Cache {
    let arquivo = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())
        .and_then(|dir| {
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            Ok(dir.join("cache.sqlite"))
        });
    match arquivo.and_then(|a| Cache::abrir(&a).map_err(|e| e.to_string())) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("não foi possível abrir o cache em disco ({e}); usando cache em memória");
            Cache::em_memoria().expect("SQLite em memória")
        }
    }
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let cache: CacheApp = Arc::new(abrir_cache(app));
            app.manage(cache);
            app.manage(IndiceApp::default());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            buscar_duplicados,
            pastas_parecidas,
            pastas_contidas,
            comparar_pastas,
            mesclar_pastas,
            unir_pastas,
            mover_para_lixeira,
            info_cache,
            limpar_cache
        ])
        .run(tauri::generate_context!())
        .expect("erro ao iniciar o aplicativo");
}
