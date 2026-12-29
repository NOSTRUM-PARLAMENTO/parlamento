---
name: parlamento
description: Orquesta sesiones de Parlamento en Deska conectando el servidor MCP de Parlamento (Rust) con tareas hijas por cámara (task_start y task_wait). Clasifica tareas por riesgo, transporta cada cámara a su modelo y familia sin inventar respuestas, ejecuta el guardia determinista y promulga planes o ADRs en Markdown. Usa este skill cuando el usuario pida usar Parlamento, iniciar una sesión parlamentaria, deliberar un plan o arquitectura por cámaras, o promulgar un decreto.
---

# Parlamento (transporte para Deska)

Conecta el servidor MCP `parlamento` (reglas, contratos BAML y estado en Rust) con las tareas hijas nativas de Deska (`tasks_list`, `task_start`, `task_wait`, `task_read`, `task_message`).

Tú eres solo el transporte. **No decides el carril, no escribes respuestas de cámaras y no saltas reglas**: Rust acepta o rechaza cada paso.

## Cuándo activar

- El usuario pide explícitamente usar **Parlamento** sobre un proyecto o decisión.
- El usuario quiere clasificar un cambio por riesgo (*Vía Rápida*, *Comisión*, *Lectura Única* o *Pleno*) y promulgar un plan o ADR validado en Markdown.

No actives este skill para preguntas directas o ediciones simples donde el usuario no pidió deliberación parlamentaria.

## Requisitos previos

1. Servidor MCP `parlamento` conectado (`parlamento mcp`).
2. Herramientas de tareas hijas de Deska (`tasks_list`, `task_start`, `task_wait`, `task_read`).
   - Si `task_start` no existe en el cliente, trabaja en **modo manual**: llama a `parlamento_prepare`, entrega el prompt al usuario y detente hasta recibir la respuesta para pasarla a `parlamento_accept`.

## Flujo paso a paso

### 0. Audiencia Previa (solo si NO es `fast_track`)

Aplica esta fase antes de `parlamento_start` cuando la petición parezca `committee`, `plenary_colosseum`, irreversible, de alto riesgo o ambigua. **Omítela en `fast_track`** (salvo que el usuario la pida) para evitar fatiga de alertas.

1. **Codebase-first:** antes de preguntar nada al usuario, consulta `parlamento_context` y lee los archivos relevantes del proyecto. Nunca preguntes algo que el código o el grafo ya responden.
2. **Entrevista acotada (estilo `grill-me`):** si quedan ramas abiertas de diseño, riesgo o alcance, resuélvelas **una pregunta a la vez** (máximo 3–5 preguntas). Cada pregunta debe incluir tu **opción recomendada** y el motivo en 1 línea.
3. **Brief de 5 partes:** el pedido final lleva **Objetivo**, **Intocable**, **Libre**, **Vara** y **Entrega**.
4. **Puerta en Rust:** en `committee` y `plenary_colosseum`, `parlamento_prepare` de `lower_house` devuelve `E_GRILL` si falta el brief.
   - Llama a `parlamento_grill` con `session_dir` para obtener las preguntas pendientes.
   - Pregunta al humano y pasa sus respuestas en `answers`. Rust las añade a la tarea.
   - Si el humano no quiere entrevista, pasa `skip_reason` con su motivo. Queda en `session.json`.
   - Un pedido que ya trae las 5 líneas `Parte:` pasa sin entrevista.

### 1. Iniciar sesión

1. Llama a `parlamento_start` con `project_path`, `prompt` y los indicadores que correspondan a la petición (`track`, `committee`, `high_risk`, `irreversible`, `urgent`).
2. Guarda `directory` como `session_dir`.
3. Si la respuesta trae `checkpoint`, el proyecto tiene `checkpoint.total` rutas sin commit. Detente antes de lanzar cámaras o agentes: muestra `checkpoint.files` al usuario y propón un commit con `git_ship` y esos archivos. Sigue solo cuando el usuario haga el commit o diga que continúes sin él. Sin commit, el diff del agente se mezcla con esos cambios y no se puede revertir solo lo suyo.
4. Llama a `tasks_list` una vez para comprobar qué harnesses/modelos están disponibles en Deska.
5. Muestra al usuario en 2–4 líneas: `track`, cámaras pendientes y máximo de rondas.

### 2. Ejecutar el bucle de cámaras

Llama a `parlamento_status` con `session_dir` y toma `pending[0]` mientras `pending` no esté vacío:

- **Si `pending[0]` es `guard`:**
  1. Llama a `parlamento_guard` solo con `session_dir`. Rust escanea la tarea y el artefacto de la sesión en milisegundos y rechaza `scan_path` y `publish`. Nunca abras una tarea de LLM para `guard`.
  2. Si `verdict` es `BLOCKED`, detente e informa los `findings` al usuario. No promulgues.

- **Si `pending[0]` es `lower_house`, `senate`, `budget` o `president`:**
  1. Llama a `parlamento_prepare` con `session_dir` y `chamber`.
  2. Lee `chamber.harness`, `chamber.model`, `chamber.family` y `request` (los mensajes del prompt BAML generado por Rust).
  3. **Despacho en Deska:**
     - En `plenary_colosseum` cuando `chamber == "senate"`, ejecuta la revisión adversarial con modelos de familias distintas (siguiendo `logic-colosseum` / `colosseum-moderator`) exigiendo explícitamente el **Deletion Test** (si borrar una capa propuesta elimina complejidad o solo la traslada) y la auditoría de **acoplamiento oculto** (*unknown unknowns* entre módulos), y devuelve el veredicto estructurado según el esquema BAML de `AuditBill`.
     - En cualquier otro caso, abre una tarea hija con `task_start` usando el `harness` y `model` de `chamber` (o el equivalente disponible en `tasks_list`, evitando repetir la familia de `lower_house` cuando ejecutes `senate`). Si el modelo asignado no tiene cuota o no existe, nombra al usuario el sustituto y la pérdida de diversidad antes de abrirlo.
     - Pasa el contenido completo del prompt en `request` e indica explícitamente a la tarea hija: **escribe únicamente el JSON que pide el contrato BAML en `<session_dir>/responses/<cámara>.json` y no edites ningún otro archivo**. Es la única escritura permitida: `task_wait` y `task_read` recortan respuestas largas.
  4. Espera con `task_wait` y comprueba que el archivo existe. No reconstruyas una respuesta recortada.
  5. Llama a `parlamento_accept` con `session_dir`, `chamber` `response_file` (ese archivo) y `used_harness`, `used_model` y `used_family` del modelo que respondió. Muestra al usuario cada entrada de `warnings`.
  6. **Si Rust rechaza la respuesta (`isError: true`):**
     - Reintenta **como máximo una vez** enviando a la tarea hija (con `task_message` o un nuevo `task_start`) el mensaje exacto de error de Rust (por ejemplo: error de parseo JSON, límite de palabras, o veto sin `constructive_alternative` / `unblock_criteria`).
     - Si vuelve a fallar, detente e informa el error al usuario.

### 3. Promulgar el decreto (lectura progresiva)

Cuando `parlamento_status` devuelva `ready_for_promulgation: true`:

1. Llama a `parlamento_promulgate` con `session_dir` y `dry_run: true`.
2. Presenta al usuario primero el **Nivel 1 (lectura de 10 segundos)** usando el `human_brief` del decreto (si existe):
   - **Qué decidimos:** `plain_summary` en lenguaje claro.
   - **Top trade-offs:** qué se descartó en el debate (`senate` / `budget`) y su consecuencia práctica (máx. 3 puntos).
   - **Techo vs. Piso:** contraste entre ambición máxima y mínimo confiable (en `plenary_colosseum` o `requires_adr`).
   - **Qué decides tú ahora:** `what_you_decide` con recomendación explícita.
   - **Siguiente escalón:** `next_level_hint` (si aporta un salto real).
3. Muestra debajo el **Nivel 2 (detalle bajo demanda)**: lista de archivos a crear/actualizar (`docs/plans/`, `.parlamento/graph/`, `docs/adr/README.md`, `docs/00-goals.md`, `docs/01-roadmap.md`) y resumen de tareas solo si el usuario quiere profundizar.
4. Si el `dry_run` devuelve `options`, muéstralas como una elección única y marca la recomendada.
   - Pasa el `id` que eligió el humano en `chosen_option`. Sin elección, Rust devuelve `E_CHOICE`.
5. Si el usuario ya autorizó escribir o confirma tras ver el `dry_run`, llama a `parlamento_promulgate` con `dry_run: false`.
6. La promulgación escribe `decree.receipt.json` en la carpeta de sesión.
   - El recibo guarda el hash de cada archivo promulgado y la opción elegida.
   - Con `PARLAMENTO_RECEIPT_KEY` va firmado con HMAC-SHA256.
   - `parlamento verify-receipt <ruta>` falla con `E_RECEIPT` si algo cambió.

### 4. Publicar con Inquisitor

Al terminar el trabajo de la sesión (tras promulgar o tras implementar el plan), publica con Inquisitor. No elijas tú entre `main`, rama o worktree:

1. Llama a `git_ship` (MCP `inquisitor`) con `repo` y, en `files`, solo los archivos de esta sesión: los de `publish_with.files` del informe de promulgación más los que editaste. Otros agentes pueden tener cambios en el mismo árbol.
2. Rust elige el carril y lo informa en `data.lane`:
   - `DIRECTO_A_MAIN`: solo documentación fuera de rutas exportables. Commit y push a `main` sin `--force`.
   - `PR_EN_RAMA`: ya estás en una rama de tarea. Commit con pruebas y PR.
   - `WORKTREE_Y_PR`: hay código o configuración en `main`. Mueve solo esos archivos a un worktree nuevo, hace commit con pruebas y abre el PR.
3. Sin `confirm`, `git_ship` devuelve el plan. Pasa `confirm: true` si el usuario pidió publicar o si `.inquisitor.json` tiene `publish.autoShip: true`.
4. Nunca hagas merge sin orden del usuario. Informa el carril, el commit y la URL del PR.
5. No hagas commit mientras un agente o una cámara siguen trabajando: el commit capturaría archivos a medio editar.

### 5. Cierre o cancelación

Si el usuario cancela la sesión o un bloqueo impide continuar, llama a `parlamento_close` con `session_dir` y, si el usuario dejó feedback, pasa `rating`, `track_fit` y `feedback`.

### 6. Segunda mirada (opcional post-ejecución)

Cuando el usuario ejecute el plan promulgado y quiera auditar el resultado contra el decreto original, o cuando haga una corrección recurrente que deba quedar como regla permanente, usa el recurso MCP `skill://parlamento/segunda-mirada.md` (o el prompt `segunda_mirada`), preferiblemente desde un hilo separado del ejecutor.

## Reglas prohibidas

- **No escribas la respuesta de ninguna cámara tú mismo.** Cada cámara debe venir de su tarea hija (o del usuario en modo manual).
- **No ejecutes CLIs de otros agentes desde la terminal** (`claude`, `cursor-agent`, `gemini`, `codex`). Usa siempre `task_start` / `task_wait`.
- **No edites `session.json` ni `*.receipts.json` a mano.** Todo cambio de estado pasa por el MCP.
- **No lances modelos sin pedido del usuario.**
