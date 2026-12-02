# Tecnología

## Componentes

| Componente | Ruta | Tecnología | Packs |
|---|---|---|---|
| Motor de duplicados | `src/scan.rs`, `src/deletion.rs`, `src/format.rs` | Rust 2024 (biblioteca `declonator`) | — |
| App de escritorio | `src/main.rs`, `src/app.rs` | Rust + eframe/egui 0.38 | — |
| Tests | módulos `#[cfg(test)]` en cada archivo | `cargo test` + `tempfile` | — |

Ningún pack de NZT cubre Rust: se sigue `rustfmt` y `clippy` por defecto.

## Dependencias

| Crate | Para qué |
|---|---|
| `eframe` | ventana y UI inmediata; la lista usa `ScrollArea::show_rows`, que solo dibuja las filas visibles |
| `rfd` | diálogo nativo de carpetas y cuadro de confirmación de Windows |
| `walkdir` | recorrer carpetas sin seguir enlaces |
| `rayon` | calcular hashes en paralelo |
| `blake3` | hash de contenido (más rápido que SHA-256) |
| `trash` | enviar a la Papelera con `IFileOperation`; con `FOF_NO_UI` lo que no entra en la Papelera se salta y se informa, nunca se borra definitivo |

## Decisiones

- **Detección en tres pasadas**: tamaño, BLAKE3 de los primeros 64 KB y BLAKE3 completo solo
  dentro de los grupos que siguen coincidiendo.
- **La búsqueda corre en un hilo aparte**; la ventana recibe el progreso por un canal y nunca se bloquea.
- **Borrado**: confirmación nativa, al menos una copia por grupo, nada que haya cambiado desde la
  búsqueda, y solo a la Papelera.
- Historia: hubo una versión WPF/.NET 10 que el usuario descartó el 2026-12-02 (su lista agrupada
  se colgaba con 20.000 grupos).
