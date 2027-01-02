---
name: adding-ast-grep-guards
description: "Writes, places, and verifies the ast-grep rules that keep an OpenLogi decision with one owner. Use when you consolidate duplicated logic, constants, or types, when you rename or move an owner that a guard names, when a second copy got past a guard, or when the ast-grep CI job fails."
---

# Add an ast-grep Guard

A guard names the owner of a decision and fails on the ingredients of that decision
anywhere else. [Single source of truth](../../../AGENTS.md#single-source-of-truth) says
when a consolidation needs a guard. Load the [ast-grep](../external/ast-grep/SKILL.md) skill for
rule syntax.

## Decide what to match

1. Name the owner API that a caller must use. If no such API exists, finish the
   consolidation first.
2. If a private field, a private constructor, or a typed value can reject the copy at
   compile time, use the type and do not write a guard.
3. List the ingredients that the next copy needs, not the text of the copy that you
   removed. The first guard for atomic writes matched `fs::write` beside `fs::rename`, so a
   copy that staged through a temporary file passed. The current guard rejects every
   rename or named temporary file outside the owner.
4. Search the tree for each ingredient with `rg`. A legitimate use decides the
   `ignores` list and the exempt functions below.

## Write the rule

Put the rule in the `.ast-grep/rules/` directory of the owning crate or of `xtask`, even
when the rule inspects other crates. Put a policy that no crate owns, such as the
workspace lint table, in `.config/ast-grep/rules/`. Add a new rule directory to
`ruleDirs` in the root `sgconfig.yml`. Put rules for one owner in one file, split by `---`.

```yaml
id: core-example-owner
language: rust
severity: error
message: Use openlogi_core::example::resolve instead of combining the inputs here.
note: |
  The failure that the duplicate caused, with its issue number.
files:
  - crates/**/*.rs
ignores:
  - crates/openlogi-core/src/example.rs
  - "**/tests.rs"
  - "**/tests/**"
rule:
  all:
    - pattern: combine($$$)
    - not:
        inside:
          kind: mod_item
          stopBy: end
          has:
            field: name
            regex: '^tests$'
```

- Use the unique ID `<area>-<fact>-owner`, and name the file after the ID.
- Make `message` an instruction that names the owner API. A developer who reads only the
  message must know which call to write.
- Write `files` and `ignores` relative to the repository root, not to the rule file.
- Exclude tests by path and by `mod tests`, as in the example, unless the guard must
  cover tests.
- Exempt one owner function inside a scanned file with `not: inside:` on its
  `function_item` name. An `ignores` entry for the whole file also hides new copies there.
- Set `stopBy: end` only when the rule must search every ancestor or descendant. The
  default stops at the direct parent or child.
- Match a name inside a string, a macro, or a metavariable with `kind` and `regex`, or
  with `constraints`. A metavariable inside a string literal never matches.
- Match both the qualified and the imported form of a call: `std::fs::rename($$$)` and
  `fs::rename($$$)`.

## Verify the rule

Run every command from the repository root.

1. Run `ast-grep scan --filter '^<id>$' --inspect summary`. The scan must report
   `effectiveRuleCount=1` and no finding.
2. Add the prohibited code to a real consumer file in another crate. Write the code in the
   form of the removed copy, and then in one other plausible form. Each form must fail
   with the rule ID. Remove the code.
3. Add a nearby legal use, such as the owner API or a test. The legal use must pass.
   Remove the code.
4. Run `ast-grep scan` and `ast-grep scan .github` with all rules. Both must pass.
   `ast-grep scan` skips hidden directories, so only the second command checks a rule over
   workflows or `.github/scripts`.

`ast-grep test` snippets do not prove `files` and `ignores`, so they do not replace
step 2. When a pattern does not match, print the tree with
`ast-grep run --lang rust --pattern '<pattern>' --debug-query=ast`.

## Change an owner or move a rule

- When you rename or move an owner, search all rules for the old name, and update the
  `message`, `ignores`, and regular expressions in the same commit. A stale name does not
  fail a scan: the guard silently stops matching, or it sends the developer to an API that
  does not exist.
- When you move rules, compare the IDs before and after, and repeat the verification.
- Keep `sgconfig.yml` at the repository root. From another directory, a scan skips the
  path-scoped rules and still passes.
- When a guard rejects legitimate code, first check whether the code is a second copy.
  Narrow the rule only for a use that the owner API cannot serve, and state that use in a
  comment in the rule.
