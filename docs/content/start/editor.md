---
title: Editor support
description: "Completion, hover help and checks for .kiln/pipeline.yaml in your editor, from the format's JSON Schema."
---

# Editor support

Kiln's pipeline format has a JSON Schema, so editors that speak YAML can complete keys, show what each one does on hover, and underline a key Kiln doesn't know as you type.

## Point your editor at the schema

Editors that use the YAML language server (VS Code with Red Hat's YAML extension, Neovim, Helix, Zed and others) read a comment on the first line of the file:

```yaml
# yaml-language-server: $schema=pipeline.schema.json
version: 0
on: [push]
jobs:
  test:
    image: alpine:3.22
    steps:
      - run: echo hello
```

The schema comes with the `kiln` command line, matching its version:

```sh
kiln schema pipeline > .kiln/pipeline.schema.json
```

Commit that file next to the pipeline, so everyone working on the repository gets the same checks, and write it again after updating `kiln`. The path in the comment is relative to the pipeline.

The docs site serves the schema of its own version too, at [`/schema/pipeline.json`](/schema/pipeline.json), for editors that fetch schemas by URL.

In JetBrains IDEs, add the file under **Settings → Languages & Frameworks → Schemas and DTDs → JSON Schema Mappings**, mapped to `.kiln/pipeline.yaml`.

## What the schema checks, and what it leaves to Kiln

The schema checks the shape of a pipeline: which keys exist where, which values each one takes (`timeout: 30m`, a concurrency policy, an output type), and names such as job and service names. Keys planned but not in v0 yet are flagged, as `kiln validate` flags them.

`kiln validate` checks everything else, and is what decides:

- every CEL expression, type-checked against the event, the jobs a job needs and their outputs;
- the rules between keys, such as a step that has both `cache:` and `secrets:`;
- jobs and components that a pipeline names but that don't exist;
- cycles in `needs:` and in `vars:`.

So a pipeline the editor accepts can still fail `kiln validate`. The other way round shouldn't happen: what the editor underlines, `kiln validate` refuses too. Kiln's tests check the schema against the compiler; if you find a pipeline where they disagree, tell us ([Feedback](../index.md#feedback)).
