// El catálogo ejecutable es catalog.json, en esta misma carpeta.
// Rust lo lee, instala las skills del plugin y aplica el guardia.
// Este archivo fija los tipos. No llames a un modelo para resolverlo.

class SkillPackage {
  name string
  roles string[]
  defaults string[]
  origin string
  source string
  scripts bool
}

class ProtocolEndpoint {
  kind string
  name string
  roles string[]
  enabled bool
  locator string
}

class CapabilityCatalog {
  skills SkillPackage[]
  protocols ProtocolEndpoint[]
}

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
