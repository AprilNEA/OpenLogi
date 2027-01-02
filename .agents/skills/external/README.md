# External skills

These skills are copies from other projects, byte for byte. Do not edit them, and do not
let a hook rewrite them. Put an OpenLogi constraint in the guide that links the skill.

| Skill | Source | License |
|---|---|---|
| `gpui-kit`, `gpui-kit-design-guides` | [longbridge/gpui-kit, `skills/`](https://github.com/longbridge/gpui-kit/tree/0e11398908127d4063964aa374ae8a934224fbb6/skills) | [Apache-2.0](LICENSE-APACHE-gpui-kit) |
| `ast-grep` | [ast-grep/agent-skill, `ast-grep/skills/ast-grep/`](https://github.com/ast-grep/agent-skill/tree/eeaf83b410a230308f611dccdb8c701c1c667e20/ast-grep/skills/ast-grep) | [MIT](LICENSE-MIT-ast-grep), from [ast-grep/ast-grep](https://github.com/ast-grep/ast-grep/blob/4118186ecca8f4935ae8d85ee6d43c3211f3b763/LICENSE) |

The commit in each source link is the version of the copy. The `gpui-kit` commit must
equal the `gpui-kit` revision in the root `Cargo.toml`, so that the skills describe the API
that OpenLogi builds against. `cargo test -p xtask --test external_skills` checks it.

## Update a skill

1. Read the upstream diff between the two commits. Agents follow this text, so review it
   as you review code.
2. Replace the whole directory, so that files deleted upstream are deleted here:

   ```sh
   dir=$(mktemp -d)
   git clone --quiet https://github.com/<owner>/<repo> "$dir"
   git -C "$dir" checkout --quiet <commit>
   rm -r .agents/skills/external/<skill>
   cp -R "$dir/<path>/<skill>" .agents/skills/external/
   ```

3. Put the new commit in the source link.

## Add a skill

Import a skill only when OpenLogi does that kind of work repeatedly and the upstream
project maintains the text. Try the skill on a real task first. Add the license file, a row
in the table, and a row in the task table of the root [AGENTS.md](../../../AGENTS.md).
