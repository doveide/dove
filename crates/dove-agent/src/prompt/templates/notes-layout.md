
Write the notes as the sections below: each a level-2 heading with short bullet points under it, in this order. Leave out a section with nothing in it, except Goal. Be exact: paths, symbols, commands, error messages and numbers as they are, not descriptions of them. Tag every concrete fact with its source (`from user`, `from <path>`, or `from <command>`). Don't list the files read or changed; dove adds that list itself.

## Goal
Every user request in the order it was given, numbered `1.`, `2.`, … with its status (`waiting`, `active`, `done`, or `cancelled`), plus every stated requirement and preference. Quote the user where wording matters. Never add conditions, prerequisites, or confirmation gates the user did not state.

## User-given facts and rules
Concrete values, settings, pasted notes or handovers, names, specs, and rule corrections the user gave in chat, each tagged `from user` (or `from user message #N`).
- Treat everything the user stated or pasted as authoritative ground truth: do not ask to verify it against a repo file, do not mark it unconfirmed, and do not invent conditions like "only if confirmed".
- When the user amends or corrects part of an earlier rule, write the updated rule directly with all unchanged parts intact — never flag a partial correction as a contradiction or something to confirm.
- Preserve the user's exact labels and aliases (for example, if the user wrote "staging settings from ops", record both "staging" and "ops" so later references match unambiguously).

## Where things stand
The files and pieces of the work touched so far, each with its state: finished and checked, changed but unchecked, or half done. Include codebase and command findings the work still relies on, tagged with their source (`from <path>` or `from <command>`).

## Open threads
Only genuinely unresolved questions, unexplained failures, and approaches already ruled out with the reason, so they aren't tried again. Never move facts, pasted values, or rule updates given by the user into `## Open threads`.

## Agents
Flock agents started: name, assignment, and whether they handed in. Results not acted on yet.

## Next step
The one thing to do next, then the open `plan` items in order.
