# Harnesses and models

Catálogo de harnesses y modelos activos para `logic-colosseum`. Cada asignación separa las familias de modelos para reducir puntos ciegos compartidos.

## Active harnesses

| Harness | Identificador en `task_start` | Modelos activos | Familia |
| --- | --- | --- | --- |
| Claude Code | `claude` | `Opus 5.5`, `Sonnet 5.5`, `Haiku 5.5` | Anthropic |
| Codex | `codex` | `GPT-6 Astra`, `Sol 6.2` | OpenAI |
| Antigravity | `antigravity` | `Gemini 4 Carbon`, `Gemini 4 Neon`, `Gemini 4 Argon`, `Gemini 4 Hydrogen`, `Gemini 3.8 Flash` | Google |

Nota sobre `antigravity`: su selector también incluye modelos de otras familias (`Claude Opus 5.5`, `Claude Sonnet 5.5` de Anthropic y `GPT-OSS 120B` de OpenAI) útiles como respaldo de harness. La separación de rivales se rige siempre por la **familia del modelo**, no por el harness. En `task_start`, `antigravity` exige el sufijo de esfuerzo en el ID: `gemini-4-carbon-medium`, `gemini-4-neon-medium`, `claude-opus-5-5-medium`, `claude-sonnet-5-5-medium`, `gpt-oss-120b-medium`.

Parlamento toma la asignación de sus cámaras de `agents/parlamento/baml_src/catalog.json`. Con un censo adoptado (`parlamento census`), las cámaras y los roles de Colosseum (`colosseum.blue`, `red`, `judge`, `moderator`) vienen del censo de la máquina y llegan en `chamber` y `colosseum_seats` de `parlamento_prepare`. Esa asignación precede a la de este archivo. Las aptitudes de cada modelo están en `agents/parlamento/baml_src/roster.json`.

Hay 3 familias independientes: Anthropic, OpenAI y Google. En formatos de 3 roles, cada rol usa una familia distinta.

## Model profiles

| Modelo | Harness | Familia | Tareas recomendadas en Colosseum | Evitar en |
| --- | --- | --- | --- | --- |
| `Opus 5.5` | `claude` | Anthropic | Arquitectura, diseño de sistemas, Blue Team, Tesis, Afirmativo, Gobierno de apertura, juez alterno | Tareas mecánicas de bajo valor |
| `Sonnet 5.5` | `claude` | Anthropic | Planificación estructurada, migraciones, orden de tareas, Oposición de cierre, respaldo de `Opus 5.5` | Enfrentarse contra `Opus 5.5` o `Haiku 5.5` como rival (misma familia) |
| `Haiku 5.5` | `claude` | Anthropic | Verificación rápida, comisiones ligeras, ensayos de bajo costo o respaldo ágil | Juez en decisiones irreversibles si `Opus 5.5` o `Carbon` están disponibles |
| `GPT-6 Astra` | `codex` | OpenAI | Red Team, Antítesis, Negativo, Oposición de apertura, auditoría crítica de planes y código | Enfrentarse contra `Sol 6.2` o `GPT-OSS 120B` como rival (misma familia) |
| `Sol 6.2` | `codex` | OpenAI | Respaldo de `GPT-6 Astra`, réplicas técnicas y auditorías rápidas en Codex | Moderación de protocolo largo si `Neon` está disponible |
| `Gemini 4 Carbon` | `antigravity` | Google | Juez principal con rúbrica numérica, Síntesis versión 2.0, análisis de contexto extenso | Tareas rápidas de formato o compresión |
| `Gemini 4 Neon` | `antigravity` | Google | Moderador (`colosseum-moderator`), verificación de hechos en Fase 0, Gobierno de cierre, Presupuesto (`budget`), respaldo ágil | Juez en decisiones irreversibles si `Carbon` está disponible |
| `Gemini 4 Argon` | `antigravity` | Google | Respaldo intermedio de Google para Gobierno de cierre o síntesis | Enfrentarse contra otra variante `Gemini 4` como rival |
| `Gemini 4 Hydrogen` | `antigravity` | Google | Armar `context-bundle.md`, comprobar límites de palabras o ensayos rápidos de bajo costo | Juez, Red Team o debates de arquitectura crítica |
| `Gemini 3.8 Flash` | `antigravity` | Google | Extracción rápida de contexto y tareas mecánicas de bajo costo | Juez, Red Team o debates de arquitectura crítica |
| `GPT-OSS 120B` | `antigravity` | OpenAI | Respaldo de familia OpenAI en `antigravity` cuando `codex` no está disponible | Enfrentarse contra `GPT-6 Astra` o `Sol 6.2` (misma familia) |

## Default assignment by format

| Formato | Rol 1 | Rol 2 | Rol 3 / Juez | Roles de cierre |
| --- | --- | --- | --- | --- |
| Red Teaming | Blue Team: `Opus 5.5` (`claude`) o `Sonnet 5.5` (`claude`) | Red Team: `GPT-6 Astra` (`codex`) | Juez: `Gemini 4 Carbon` (`antigravity`) | — |
| Dialéctica | Tesis: `Opus 5.5` (`claude`) o `Sonnet 5.5` (`claude`) | Antítesis: `GPT-6 Astra` (`codex`) | Síntesis: `Gemini 4 Carbon` (`antigravity`) | — |
| Lincoln-Douglas | Afirmativo: `Opus 5.5` (`claude`) o `Sonnet 5.5` (`claude`) | Negativo: `GPT-6 Astra` (`codex`) | Juez: `Gemini 4 Carbon` (`antigravity`) | — |
| Parlamentario Británico | GA: `Opus 5.5` (`claude`) | OA: `GPT-6 Astra` (`codex`) | Juez: `Gemini 4 Carbon` (`antigravity`) | GC: `Gemini 4 Neon` (`antigravity`), OC: `Sonnet 5.5` (`claude`) |

Criterio para elegir en Claude Code (`claude`):

- Usa `Opus 5.5` para diseño de arquitectura, contratos, UI/UX o decisiones con matices de producto.
- Usa `Sonnet 5.5` para planes de ejecución, migraciones, orden de tareas y criterios operativos.
- Usa `Haiku 5.5` para comprobaciones rápidas o comisiones de bajo costo.

Moderador por defecto: `Gemini 4 Neon` (`antigravity`). Si la sesión corre en Claude Code, el moderador puede correr en `Sonnet 5.5` o `Haiku 5.5` (`claude`).

## Family separation rules

1. No asignes modelos de Anthropic (`Opus 5.5`, `Sonnet 5.5`, `Haiku 5.5`) entre sí como rivales en un debate de dos bandos, aunque corran en harnesses distintos (`claude` vs `antigravity`).
2. No asignes modelos de OpenAI (`GPT-6 Astra`, `Sol 6.2`, `GPT-OSS 120B`) entre sí como rivales en un debate de dos bandos.
3. No asignes variantes de Google (`Gemini 4 Carbon`, `Neon`, `Argon`, `Hydrogen`, `Gemini 3.8 Flash`) entre sí como rivales en un debate de dos bandos.
4. El juez nunca participa como debatiente en el mismo debate.
5. En Parlamentario Británico, cada lado (Gobierno y Oposición) combina dos familias distintas. El juez (`Gemini 4 Carbon`) queda fuera de los cuatro bandos.

## Fallback plan

Si un modelo o harness falla 2 veces al iniciar (sin cuota, error de red o tiempo agotado), aplica el reemplazo de esta tabla solo con aprobación del usuario. Sin aprobación, cancela el debate y registra el motivo.

| Rol caído | Reemplazo recomendado | Ajuste de familias |
| --- | --- | --- |
| `GPT-6 Astra` (`codex`) como atacante u oposición | `Sol 6.2` (`codex`) o `GPT-OSS 120B` (`antigravity`) | Sin cambio de familia (OpenAI). Si falla toda la familia OpenAI, pasa a `Gemini 4 Carbon` (`antigravity`) con nota de sesgo |
| `Opus 5.5` (`claude`) | `Sonnet 5.5` (`claude`) o `Claude Opus 5.5` (`antigravity`) | Sin cambio de familia (Anthropic) |
| `Sonnet 5.5` (`claude`) | `Opus 5.5` (`claude`) o `Haiku 5.5` (`claude`) | Sin cambio de familia (Anthropic) |
| `Gemini 4 Carbon` (`antigravity`) como juez | `Gemini 4 Neon` (`antigravity`) o `Gemini 4 Argon` (`antigravity`) | Si todo `antigravity` falla, quedan 2 familias: asigna `Opus 5.5` (`claude`) o `Sol 6.2` (`codex`) como juez solo si no debatió, o cancela con registro |
| `Gemini 4 Neon` (`antigravity`) en GC o moderación | `Gemini 4 Hydrogen` (`antigravity`) para moderar; `Gemini 4 Argon` (`antigravity`) para GC | Sin cambio de familia (Google) |
