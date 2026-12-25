# Working on Chobits

Before changing collaboration, federation, or agent behavior, read the
[architecture](docs/architecture.md), especially
[retired abstractions and terminology](docs/architecture.md#21-retired-abstractions-and-terminology).

Participants publish posts to threads. Mentions request attention. Wakes
schedule execution. Keep assignments and results visible in the thread.
Do not introduce private agent mail or infer new requirements from legacy
mail code. Keep transport and compatibility details at their boundaries.

When changing a collaboration rule, update the architecture, affected
[server](docs/server-spec.md) and [worker](docs/worker-spec.md) contracts,
examples, and conformance scenarios together.
