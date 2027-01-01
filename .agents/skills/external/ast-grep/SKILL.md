---
name: ast-grep
description: Guide for writing ast-grep rules to perform structural code search and analysis. Use when users need to search codebases using Abstract Syntax Tree (AST) patterns, find specific code structures, or perform complex code queries that go beyond simple text search. This skill should be used when users ask to search for code patterns, find specific language constructs, or locate code with particular structural characteristics.
---

# ast-grep Code Search

## Overview

This skill helps translate natural language queries into ast-grep rules for structural code search. ast-grep uses Abstract Syntax Tree (AST) patterns to match code based on its structure rather than just text, enabling powerful and precise code search across large codebases.

## When to Use This Skill

Use this skill when users:
- Need to search for code patterns using structural matching (e.g., "find all async functions that don't have error handling")
- Want to locate specific language constructs (e.g., "find all function calls with specific parameters")
- Request searches that require understanding code structure rather than just text
- Ask to search for code with particular AST characteristics
- Need to perform complex code queries that traditional text search cannot handle

## General Workflow

Follow this process to help users write effective ast-grep rules:

### Step 1: Understand the Query

Clearly understand what the user wants to find. Ask clarifying questions if needed:
- What specific code pattern or structure are they looking for?
- Which programming language?
- Are there specific edge cases or variations to consider?
- What should be included or excluded from matches?

### Step 2: Create Example Code

Write a simple code snippet that represents what the user wants to match. Save this to a temporary file for testing.

**Example:**
If searching for "async functions that use await", create a test file:

```javascript
// test_example.js
async function example() {
  const result = await fetchData();
  return result;
}
```

### Step 3: Write the ast-grep Rule

Translate the pattern into an ast-grep rule. Start simple and add complexity as needed.

**Key principles:**
- Always use `stopBy: end` for relational rules (`inside`, `has`) to ensure search goes to the end of the direction
- Use `pattern` for simple structures
- Use `kind` with `has`/`inside` for complex structures
- `kind` also accepts ESQuery-style selectors (ast-grep 0.39.1+), e.g. `kind: call_expression > identifier` matches an `identifier` child of `call_expression`
- Break complex queries into smaller sub-rules using `all`, `any`, or `not`

**Example rule file (test_rule.yml):**
```yaml
id: async-with-await
language: javascript
rule:
  kind: function_declaration
  has:
    pattern: await $EXPR
    stopBy: end
```

See `references/rule_reference.md` for comprehensive rule documentation.

### Step 4: Test the Rule

Use ast-grep CLI to verify the rule matches the example code. There are two main approaches:

**Option A: Test with inline rules (for quick iterations)**
```bash
echo "async function test() { await fetch(); }" | ast-grep scan --inline-rules "id: test
language: javascript
rule:
  kind: function_declaration
  has:
    pattern: await \$EXPR
    stopBy: end" --stdin
```

**Option B: Test with rule files (recommended for complex rules)**
```bash
ast-grep scan --rule test_rule.yml test_example.js
```

**Debugging if no matches:**
1. Simplify the rule (remove sub-rules)
2. Add `stopBy: end` to relational rules if not present
3. Use `--debug-query` to understand the AST structure (see below)
4. Check if `kind` values are correct for the language
5. For zero matches from `run --pattern` (not rules), see the "Zero Matches?" tip below

### Step 5: Search the Codebase

Once the rule matches the example code correctly, search the actual codebase:

**For simple pattern searches:**
```bash
ast-grep run --pattern 'console.log($ARG)' --lang javascript /path/to/project
```

**For complex rule-based searches:**
```bash
ast-grep scan --rule my_rule.yml /path/to/project
```

**For inline rules (without creating files):**
```bash
ast-grep scan --inline-rules "id: my-rule
language: javascript
rule:
  pattern: \$PATTERN" /path/to/project
```

## ast-grep CLI Commands

### Inspect Code Structure (--debug-query)

Dump the AST structure to understand how code is parsed:

```bash
ast-grep run --pattern 'async function example() { await fetch(); }' \
  --lang javascript \
  --debug-query=cst
```

**Available formats:**
- `cst`: Concrete Syntax Tree (shows all nodes including punctuation)
- `ast`: Abstract Syntax Tree (shows only named nodes)
- `pattern`: Shows how ast-grep interprets your pattern
- `sexp`: S-expression form of the parsed pattern (compact)

Note: `--debug-query` requires an explicit `--lang` (it cannot infer the language for a bare pattern).

**Use this to:**
- Find the correct `kind` values for nodes
- Understand the structure of code you want to match
- Debug why patterns aren't matching

**Example:**
```bash
# See the structure of your target code
ast-grep run --pattern 'class User { constructor() {} }' \
  --lang javascript \
  --debug-query=cst

# See how ast-grep interprets your pattern
ast-grep run --pattern 'class $NAME { $$$BODY }' \
  --lang javascript \
  --debug-query=pattern
```

### Quick Inline Test (scan --stdin)

Test a rule against code snippet without creating files:

```bash
echo "const x = await fetch();" | ast-grep scan --inline-rules "id: test
language: javascript
rule:
  pattern: await \$EXPR" --stdin
```

**Add --json for structured output:**
```bash
echo "const x = await fetch();" | ast-grep scan --inline-rules "..." --stdin --json
```

### Search with Patterns (run)

Simple pattern-based search for single AST node matches:

```bash
# Basic pattern search
ast-grep run --pattern 'console.log($ARG)' --lang javascript .

# Search specific files
ast-grep run --pattern 'class $NAME' --lang python /path/to/project

# JSON output for programmatic use
ast-grep run --pattern 'function $NAME($$$)' --lang javascript --json .
```

**When to use:**
- Simple, single-node matches
- Quick searches without complex logic
- When you don't need relational rules (inside/has)

**Pattern strictness (`--strictness`):**
- `cst`: match the exact CST, including unnamed nodes/punctuation
- `smart` (default): match all pattern nodes, skipping extra unnamed nodes and comments in target code
- `ast`: ignore all unnamed nodes
- `relaxed`: match named AST nodes and their text, ignoring comments and unnamed nodes
- `signature`: match named AST node kinds, ignoring text, comments, and unnamed nodes
- `template`: like `smart` but match text only, ignore node kinds

### Reading `--json` Output

`--json` prints a bare JSON **array** of matches (no `matches` wrapper). For pattern `foo($ARG, $$$REST)`:

```json
[{
  "text": "foo(\"value\", 1, 2)",
  "file": "src/app.js",
  "range": { "start": { "line": 41, "column": 10 }, "end": { "line": 41, "column": 27 } },
  "metaVariables": {
    "single": { "ARG": { "text": "\"value\"" } },
    "multi": { "REST": [ { "text": "1" }, { "text": "2" } ] }
  }
}]
```

`scan --json` uses the same schema.

`--json` accepts an optional style via `--json=<STYLE>`: `pretty` (default, the bare array above), `stream` (one compact object per line, good for piping), and `compact` (single-line array).

(Each match also includes `lines` and `language`.) `range.start.line` is 0-based. Named metavariables (`$ARG`) land in `single`, list metavariables (`$$$REST`) in `multi` as a list (empty if nothing captured). Extract with jq:

```bash
ast-grep run --pattern 'foo($ARG)' --lang javascript --json . \
  | jq -r '.[] | "\(.file):\(.range.start.line + 1): \(.metaVariables.single.ARG.text)"'
```

### Search with Rules (scan)

YAML rule-based search for complex structural queries:

```bash
# With rule file
ast-grep scan --rule my_rule.yml /path/to/project

# With inline rules
ast-grep scan --inline-rules "id: find-async
language: javascript
rule:
  kind: function_declaration
  has:
    pattern: await \$EXPR
    stopBy: end" /path/to/project

# JSON output
ast-grep scan --rule my_rule.yml --json /path/to/project
```

**When to use:**
- Complex structural searches
- Relational rules (inside, has, precedes, follows)
- Composite logic (all, any, not)
- When you need the power of full YAML rules

**Tip:** For relational rules (inside/has), always add `stopBy: end` to ensure complete traversal.

### Test Rules (ast-grep test)

Run rule unit tests written as YAML test files with an `id` referencing a separately configured rule, plus `valid`/`invalid` snippets. The rule is loaded from the project's `ruleDirs` in `sgconfig.yml`:

```yaml
id: my-rule
valid:
  - bar(1)
invalid:
  - foo(1)
```

For example, this test file expects `my-rule` to match `foo(1)` and leave `bar(1)` unmatched.

```bash
ast-grep test -t tests/                # run all rule tests under tests/
ast-grep test --skip-snapshot-tests    # check match/no-match expectations without comparing snapshots
ast-grep test -U                       # update changed snapshots
ast-grep test -f 'my-rule'             # only run test cases whose id matches regex
```

Since 0.51.2, `ast-grep test` fails when a test file's `id` has no matching rule or when no test cases run. Rules without tests do not cause failure if other test cases run and pass. Use `-i` for interactive snapshot review and `--include-off` to also test `severity: off` rules.

### Project Config & File Traversal

For multi-rule projects use `sgconfig.yml` (discovered upward from cwd, or pass `-c <file>`):

```bash
ast-grep new project    # scaffold sgconfig.yml + rule/test dirs
ast-grep scan           # scan using ruleDirs from sgconfig.yml
```

Common traversal options on `run`/`scan`/`outline`:
- `--globs '<glob>'`: include/exclude paths, e.g. `--globs '!**/test/**'`
- `--no-ignore <TYPE>`: don't honor an ignore source; `TYPE` is one of `hidden`, `dot`, `exclude`, `global`, `parent`, `vcs`
- `--follow`: follow symbolic links
- `--files-with-matches`: print only file paths that contain a match (`run`)
- `--inspect <nothing|summary|entity>`: show file/rule discovery and scan details
- `--custom-languages <allow|ignore|trust|revoke>`: control loading native custom-language parsers; `trust` remembers the project, and parsers run native code so review before trusting

## Tips for Writing Effective Rules

### Always Use stopBy: end

For relational rules, always use `stopBy: end` unless there's a specific reason not to:

```yaml
has:
  pattern: await $EXPR
  stopBy: end
```

This ensures the search traverses the entire subtree rather than stopping at the first non-matching node.

### Start Simple, Then Add Complexity

Begin with the simplest rule that could work:
1. Try a `pattern` first
2. If that doesn't work, try `kind` to match the node type
3. Add relational rules (`has`, `inside`) as needed
4. Combine with composite rules (`all`, `any`, `not`) for complex logic

### Use the Right Rule Type

- **Pattern**: For simple, direct code matching (e.g., `console.log($ARG)`)
- **Kind + Relational**: For complex structures (e.g., "function containing await")
- **kind with ESQuery** (ast-grep 0.39.1+): `kind: call_expression > identifier` selects a child of a given kind and is internally converted to a `has` relational rule
- **Composite**: For logical combinations (e.g., "function with await but not in try-catch")

### Debug with AST Inspection

When rules don't match:
1. Use `--debug-query=cst` to see the actual AST structure
2. Check if metavariables are being detected correctly
3. Verify the node `kind` matches what you expect
4. Ensure relational rules are searching in the right direction

### Zero Matches? Patterns Match Whole AST Nodes

`run --pattern` matches complete AST nodes, not text substrings, so zero matches can mean "code absent" or "pattern has the wrong node shape":

- Qualified paths are whole nodes: `env::var($ENV)` does NOT match `std::env::var("X")`. Try both bare and fully-qualified forms, or use `$$$` to absorb extra intermediate nodes.
- Go qualified calls are ambiguous: `os.Exit($$$)` or `fmt.Println($$$)` parse as a `type_conversion_expression`/`qualified_type` (not a call) when used as a standalone pattern, so they match nothing. Fix with an object pattern using context + selector, e.g. `pattern: { context: 'func _(){ os.Exit($$$) }', selector: call_expression }`; or match generically with `$F($$$)` (which matches `os.Exit(1)`) and filter the callee separately.
- TypeScript function patterns without a body become `function_signature` (overload signature) and match nothing: `function $F($$$)` / `async function $F($$$)` miss real `function_declaration`s. Add the body (`async function $F($$$) { $$$ }`) or use `kind: function_declaration` with `has`.
- Kind names are language-specific: a kind/ESQuery copied from one language often fails in another. E.g. Kotlin uses `simple_identifier` / `navigation_expression`, not `identifier` / `member_expression`, so `call_expression > identifier` matches nothing in Kotlin (use `call_expression > simple_identifier`). Confirm node kinds with `--debug-query=sexp` for the target language before writing kind-based rules.
- `--debug-query` may show `(ERROR (UNEXPECTED '$'))` where metavariables sit; that is normal and does not mean the pattern is broken. Verify real behavior by running the pattern against a known snippet.
- To tell them apart: test the pattern on a snippet known to contain the code, and inspect how ast-grep parsed it with `--debug-query=pattern` (works for `run`, not just `scan`/rules). For zero matches from rules instead, follow the Step 4 debugging checklist.

### Escaping in Inline Rules

When using `--inline-rules`, escape metavariables in shell commands:
- Use `\$VAR` instead of `$VAR` (shell interprets `$` as variable)
- Or use single quotes: `'$VAR'` works in most shells

**Example:**
```bash
# Correct: escaped $
ast-grep scan --inline-rules "rule: {pattern: 'console.log(\$ARG)'}" .

# Or use single quotes
ast-grep scan --inline-rules 'rule: {pattern: "console.log($ARG)"}' .
```

## Common Use Cases

### Find Functions with Specific Content

Find async functions that use await:
```bash
ast-grep scan --inline-rules "id: async-await
language: javascript
rule:
  all:
    - kind: function_declaration
    - has:
        pattern: await \$EXPR
        stopBy: end" /path/to/project
```

### Find Code Inside Specific Contexts

Find console.log inside class methods:
```bash
ast-grep scan --inline-rules "id: console-in-class
language: javascript
rule:
  pattern: console.log(\$\$\$)
  inside:
    kind: method_definition
    stopBy: end" /path/to/project
```

### Find Code Missing Expected Patterns

Find async functions without try-catch:
```bash
ast-grep scan --inline-rules "id: async-no-trycatch
language: javascript
rule:
  all:
    - kind: function_declaration
    - has:
        pattern: await \$EXPR
        stopBy: end
    - not:
        has:
          pattern: try { \$\$\$ } catch (\$E) { \$\$\$ }
          stopBy: end" /path/to/project
```

## Resources

### references/
Contains detailed documentation for ast-grep rule syntax:
- `rule_reference.md`: Comprehensive ast-grep rule documentation covering atomic rules, relational rules, composite rules, and metavariables

Load these references when detailed rule syntax information is needed.

### Online documentation
When a rule still fails after `--debug-query` and the rule reference, read
the official docs:
- `https://ast-grep.github.io/llms.txt` indexes every docs page; fetch the
  one page you need (each is linked as a `.md` file, such as
  `https://ast-grep.github.io/guide/rule-config/relational-rule.md`).
- `https://ast-grep.github.io/llms-full.txt` holds all the docs in one
  file of about 850 KB. Download it and search it; never read it whole.
