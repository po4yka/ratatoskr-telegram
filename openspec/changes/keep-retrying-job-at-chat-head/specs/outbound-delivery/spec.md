## ADDED Requirements

### Requirement: A retrying job keeps its place at the head of its chat

Within one chat and one delivery class, the sender SHALL NOT claim a job while an earlier job of
that chat and class waits in `retry_wait`. The waiting job SHALL keep its place until it is sent,
fails permanently, or is superseded, whatever put it in `retry_wait`: a transient Bot API failure, a
`429`, or a local rate-limit deferral. A job that waits in `ready` with a future `next_attempt_at`
SHALL NOT block later jobs, and the priority between delivery classes SHALL NOT change.

#### Scenario: A transient failure does not let a later message overtake

- **WHEN** chat A has jobs A1 and A2, the Bot API refuses A1 with a transient error, and A2 is due
  before A1's backoff ends
- **THEN** no job of chat A is claimed until A1's backoff ends, and the fake Bot API receives A1, A1,
  then A2

#### Scenario: A retrying notification does not hold back a direct response

- **WHEN** chat A has a notification in `retry_wait` and a later direct response that is due
- **THEN** the direct response is claimed before the notification's backoff ends

### Requirement: Concurrent claims keep one job in flight per chat

Two or more claims that run at the same time, from one sender process or from several, SHALL NOT
claim two jobs of the same chat. A claim SHALL decide which chats are idle from a view that includes
every claim committed before it.

#### Scenario: Two claims race on one chat

- **WHEN** chat A has three due jobs, none is in flight, and two claims run at the same time
- **THEN** exactly one job of chat A is claimed, and the other claim returns no job of chat A
