# Dialectic

Construye una propuesta mejor a partir de una propuesta y su ataque. Ningún equipo gana: el resultado es la versión 2.0.

El esquema tesis-antítesis-síntesis es de Fichte. Hegel no lo usó con esos nombres.

## Roles

| Rol | Meta | Prohibido | Modelo por defecto |
| --- | --- | --- | --- |
| Tesis | Proponer la mejor solución inicial, con métricas | Proponer una solución sin métricas | `Opus 5.5` o `Sonnet 5.5` (`claude`) |
| Antítesis | Suponer que la Tesis fracasa y proponer la alternativa opuesta | Corregir la Tesis | `GPT-6 Astra` (`codex`) |
| Síntesis | Integrar lo que sobrevive en una versión 2.0 | Ignorar un punto de falla | `Gemini 4 Carbon` (`antigravity`) |

La Síntesis usa un modelo de una familia distinta de la Tesis y de la Antítesis.

## Word limits

- Tesis, Antítesis y Síntesis: 900 palabras o menos por turno.
- Comprobación (réplica de Antítesis): 400 palabras o menos.

## Protocol

Máximo: 1 ciclo y 1 comprobación. Llamadas: 4. Un segundo ciclo cuesta 4 llamadas más y necesita la aprobación del usuario.

1. **Tesis** propone la solución (900 palabras o menos). Declara 3 métricas o menos con un valor: costo, tiempo, rendimiento u otra que pida el usuario.
2. **Antítesis** entrega (900 palabras o menos):
   - exactamente 3 puntos únicos de falla, cada uno con su escenario;
   - una alternativa opuesta en el eje principal, con las mismas métricas.
3. **Síntesis** entrega la versión 2.0 (900 palabras o menos). Para cada punto de falla escribe `resuelto`, `mitigado` o `aceptado`, con el cambio. Para cada métrica escribe el valor nuevo.
4. **Comprobación.** La Antítesis lee la versión 2.0 (400 palabras o menos) y marca cada punto de falla: `resuelto` o `abierto`, con el motivo.

## Score

| Criterio | Puntos |
| --- | --- |
| Cada punto de falla `resuelto` en la comprobación | 2 |
| Cada punto de falla `mitigado` en la comprobación | 1 |
| Cada métrica que mejora o se mantiene | 1 |
| Cada métrica que empeora sin motivo | -1 |

Máximo: 9 puntos. Con 5 puntos o menos, el veredicto recomienda un segundo ciclo.

## Prompts

Antítesis:

```text
Supón que esta propuesta fracasa en producción. Encuentra exactamente 3 puntos únicos de
falla. Cada uno cita la parte de la propuesta y describe el escenario del fallo.
Después propone una alternativa opuesta en el eje principal, con las mismas métricas.
No corrijas la propuesta. 900 palabras o menos. Sin frases de cortesía.
Propuesta: {tesis}
```

Síntesis:

```text
Crea la versión 2.0. Conserva de la Tesis lo que el ataque no rompió. Toma de la
alternativa lo que resuelve un punto de falla. Para cada punto de falla escribe resuelto,
mitigado o aceptado, con el cambio. Para cada métrica escribe el valor nuevo.
900 palabras o menos.
Tesis: {tesis}
Antítesis: {antitesis}
```
