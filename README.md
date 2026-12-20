# Arquivos Repetidos

Aplicativo desktop (Rust + [Tauri 2](https://tauri.app)) para encontrar arquivos
duplicados e comparar pastas pelo **conteúdo**, não pelo nome.

## Funcionalidades

- **Análise de arquivos**: agrupa arquivos com conteúdo idêntico (SHA-256) e
  mostra o espaço recuperável.
  - Pastas idênticas, pastas parecidas (similaridade configurável, padrão 90%)
    e pastas contidas em outras.
  - Árvore lateral para excluir subpastas da análise e modo foco por pasta,
    com seleção em massa das cópias.
  - Envio para a lixeira de arquivos selecionados ou de um grupo inteiro
    (com confirmação).
- **Comparar pastas**: mostra o que existe só em A, só em B e em ambas.
  - Mover A ou B para a lixeira.
  - Juntar o que falta de uma pasta na outra e descartar a origem.
  - Unir as duas numa pasta nova e descartar as originais.
- **Cache de hashes** em SQLite: reanálises da mesma pasta só recalculam
  arquivos novos ou alterados (validado por tamanho e data de modificação).

Nada é apagado permanentemente: toda remoção vai para a lixeira do sistema, e
as operações de juntar/unir conferem o conteúdo antes de descartar qualquer pasta.

## Requisitos

- Rust estável (via [rustup](https://rustup.rs))
- Dependências de sistema do Tauri — veja
  <https://tauri.app/start/prerequisites/>. No Fedora:

  ```sh
  sudo dnf install webkit2gtk4.1-devel openssl-devel curl wget file \
      libappindicator-gtk3-devel librsvg2-devel
  sudo dnf group install c-development
  ```

Não é preciso Node.js: a interface é HTML/CSS/JS puro, embutido no binário.

## Uso

```sh
cargo run              # modo desenvolvimento
cargo run --release    # build otimizado
cargo test             # testes
cargo clippy           # lint
```

Para gerar instaladores (`.deb`, `.rpm`, AppImage), instale a CLI do Tauri e
rode na raiz do projeto:

```sh
cargo install tauri-cli --version "^2"
cargo tauri build
```

## Estrutura

```
├── Cargo.toml          # workspace
├── src/                # interface (index.html, main.js, styles.css)
└── src-tauri/
    ├── Cargo.toml
    ├── tauri.conf.json
    ├── capabilities/   # permissões do frontend
    ├── icons/
    └── src/
        ├── main.rs     # comandos Tauri
        ├── busca.rs    # listagem, hashing e grupos de duplicados
        ├── cache.rs    # cache SQLite de hashes
        ├── parecidas.rs  # pastas parecidas e contidas
        └── mesclar.rs  # juntar/unir pastas com conferência
```

O cache fica em `~/.local/share/com.arquivosrepetidos.app/cache.sqlite` e pode
ser limpo pelas configurações (⚙) do app.

## Licença

[MIT](LICENSE)
