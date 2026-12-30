// Tipos del informe del guardia. El guardia es código Rust y no llama a un modelo;
// estos tipos viven aquí porque comparten `Verdict` con los contratos de cámara.
// El catálogo ejecutable es catalog.json y sus tipos están en src/workspace/catalog.rs.

enum GuardKind {
  SECRET
  PERSONAL
  CONTEXT
}

class GuardFinding {
  kind GuardKind
  path string
  detail string
}

class GuardReport {
  verdict Verdict
  findings GuardFinding[]
}
