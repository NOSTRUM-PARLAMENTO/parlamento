# Supervisor por checkpoints sobre worktrees

Protocolo ligero de supervisión determinista para coordinar **2–4 workers** aislados en worktrees Git ([Plan 007](../../../docs/plans/archive/007-inquisitor-task-isolation.md)) sin quemar cuota ni hacer llamadas automáticas a LLM.

## Límites inmutables

- **Tope de workers:** mínimo `2`, máximo `4` workers en paralelo (`E_SUPERVISOR_CAP`).
- **Aislamiento obligatorio:** cada worker corre en su propio `worktree` y rama dedicada vía Inquisitor (`git_start_task`); colisiones bloquean con `E_WORKTREE_COLLISION`.
- **Techo de tokens:** `<= 100 000` tokens por lote (`E_BUDGET`).
- **Cero auto-merge:** el supervisor nunca fusiona ramas ni aprueba PRs; entrega un resumen ejecutivo para firma humana.

## Flujo en 4 pasos

1. **Aislar:** abrir `2–4` worktrees con `git_start_task` (uno por sub-tarea independiente) y fijar `token_budget` por worker.
2. **Vigilar checkpoints (0 tok):** al cierre de cada hito, ejecutar `parlamento_check` (golpea `check-cache.jsonl` si el árbol no cambió), `parlamento_guard` y verificar `total_tokens_used <= token_ceiling`.
3. **Evaluación ciega (*blind eval*):** si dos workers compiten sobre la misma decisión, evaluar resultados anonimizados con `colosseum_debate` invirtiendo orden ante margen `<= 2` puntos.
4. **Escalar al humano:** emitir `CheckpointBrief` con estado (`READY_FOR_HUMAN_APPROVAL` o `BLOCKED`), bloqueos exactos y decisión concreta a firmar.
