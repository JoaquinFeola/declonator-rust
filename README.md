# Declonator

App de escritorio para Windows, escrita en Rust, que encuentra archivos duplicados (mismo
contenido, aunque tengan otro nombre) y te deja enviar las copias que sobran a la Papelera de
reciclaje. Nada se borra sin tu confirmación.

## Uso

1. Agregá una o más carpetas (botón, arrastrándolas a la ventana, o como argumento:
   `declonator.exe "D:\Fotos" "E:\Backup"`).
2. **Buscar duplicados**. Los resultados aparecen agrupados, ordenados por espacio recuperable.
3. Marcá las copias a eliminar: con la casilla de cada fila o con *Marcar todas menos la más
   antigua / más reciente*. Doble clic en el nombre o la carpeta abre la ubicación en el
   Explorador; clic derecho muestra más opciones.
4. **Enviar marcados a la Papelera…** muestra cuántos archivos y cuánto espacio, y pide confirmación.

## Reglas de seguridad al eliminar

- De cada grupo queda siempre al menos una copia: si marcás todas, ese grupo no se toca.
- Si un archivo cambió o desapareció desde la búsqueda, no se elimina.
- Solo se envía a la Papelera. Lo que la Papelera no acepta (unidades de red, archivos demasiado
  grandes) se informa y queda en su lugar; nunca se borra definitivamente.

## Cómo detecta duplicados

Por tamaño → BLAKE3 de los primeros 64 KB → BLAKE3 completo, en paralelo. Así la mayoría de los
archivos nunca se leen. Ignora archivos vacíos, de sistema, enlaces y (por defecto) ocultos.
La lista dibuja solo las filas visibles, así que no se traba con decenas de miles de resultados.

## Desarrollo

Requiere Rust (stable).

```powershell
cargo test
cargo run --release
```

El ejecutable queda en `target\release\declonator.exe` y no necesita instalar nada más.
