---
name: pacgate-legal-skills
description: Discover and read the bundled default legal skills (百宸法律 Word 文档、百宸报价书、IMA 笔记与知识库, contract/NDA review playbooks) through the pacgate-qm bridge. Use when QM collaboration needs to know which legal skills the deployment ships or to read one skill's instructions before handing work to deer-flow.
---

The deployment ships read-only default legal skills, the same set deer-flow loads:

| Skill | Purpose |
| --- | --- |
| `baichen-legal-docx` | 百宸 brand-format Chinese legal Word documents (internal review memo, external issues matrix, feasibility report) |
| `pacgate-legal-quotation` | 百宸 legal service quotations / proposals (DOCX + HTML) |
| `ima-skill` | IMA notes and knowledge-base operations (requires IMA credentials and internet) |
| `deliverable-docx` | Measured officecli recipe for branded .docx / .xlsx / .pptx deliverables |
| `cn-contract-review`, `cn-nda-review` | Chinese-law contract / NDA review playbooks |
| `en-contract-review`, `en-nda-review` | Common-law contract / NDA review playbooks |
| `matter-scoping`, `openui-cards` | Matter binding; inline structured cards |

Use `pacgate-qm skills` to list the bundled skills (name, description, path, file_count).

Use `pacgate-qm skill <name>` to read one skill's full `SKILL.md` and the relative paths of its supporting files.

## Rules

- The skills are read-only seeds. They cannot be edited here; the instructions in a skill are for deer-flow's research workspace to execute.
- Do not fabricate skill names. Discover them first with `pacgate-qm skills`.
- The 百宸 skills call `officecli`, which is present in the deer-flow container but NOT in this sandbox. For a branded 百宸 DOCX/报价书, hand the task to deer-flow (its `baichen-legal-docx` / `pacgate-legal-quotation` seeds run there) rather than trying to run the generator here.
- `ima-skill` calls the IMA API (ima.qq.com) with user credentials. The credential files (`~/.config/ima/client_id`, `~/.config/ima/api_key`) are mounted into the **deer-flow** container only - this qm sandbox does not carry them. They stay on the tenant's machine except as authentication headers on requests to `ima.qq.com`; nothing else is sent there unless the firm configures credentials and invokes the skill.