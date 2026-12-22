# E2E сценарій: нарахування коштів у MIRASET Chain

Статус: опис існуючої експериментальної/devnet-реалізації (HotStuff ізольовано як
experimental/devnet-only до прийняття протокольного ADR-0016). Цей сценарій не
замінює ADR-0013 (Sui-координатор) і не тверджує, що економіка розгорнута — він
описує механізм, який реально реалізовано у коді й покрито тестами
`tests/pocc_settlement.rs`.

Усі посилання на код наведені для ревізії робочого дерева станом на 2026-12-02.

## 1. Компоненти, що беруть участь

| Компонент | Файл | Роль у нарахуванні |
|---|---|---|
| `MirasetApp` (App<K> для hotstuff_rs) | `src/app/chain_app.rs` | Детерміноване виробництво/валідація блоків; вибір tx/receipts із mempool у блок |
| `BlockExecution` | `src/app/chain_app/execution.rs` | Інкрементальне застосування tx і receipts до стану з checked-арифметикою |
| `Mempool` | `src/mempool/pool.rs` | Прийом/дедуплікація tx і receipts, вердикти `TxVerdict`/`ReceiptVerdict` |
| `Transaction`, `ComputeReceipt`, `WorkerInfo`, `AccountState`, `EpochInfo`, `EpochRewardConfig`, `ProtocolParams` | `src/core/types.rs` | Доменні типи; канонічне кодування; формули розподілу винагород |
| Consensus (Chained HotStuff, vendored `lib/hotstuff_rs`) | `src/consensus/`, `ARCHITECTURE.md:28` | Упорядкування та фіналізація блоків 3-ланковим ланцюжком `Prepare→PreCommit→Commit` |
| `SafetyStore` / `ChainStore` | `src/storage/`, `src/consensus/safety_halt.rs` | Довговічне збереження vote/lock-стану та commit-бандлів; fail-closed recovery |
| RPC (Axum) | `src/rpc/server.rs` | Прийом tx/receipts (`accepted`/`admitted`), запити фіналізованого стану |
| `Signer` / signing guard | `src/signer/`, `src/consensus/signing_guard.rs` | Purpose-bound підписи; halt при подвійному голосуванні |

Ключі стану (формат у `KVStore`):
- `acc:<address>` → `AccountState{balance, nonce}`
- `worker:<worker_id>` → `WorkerInfo{stake, completed_tasks, epoch_tokens, owner_address, active, unbonding, vram_gib, uptime_bps, …}`
- `slashes:<worker_id>` → `Vec<SlashRecord>` (останні 32 slash-и, найстаріший першим; пишеться governance `Slash` і upheld challenge)
- `task:<task_id>` → `settled` (маркер anti-replay)
- `allowance:<client>:<coordinator_lower>` → `u64` (залишок дозволу списання; 0 = видалено)
- `epoch:current`, `epoch:info:<epoch_id>` → `EpochInfo`
- `params:protocol` → `ProtocolParams`
- `state:commitment_root` → домен-розділений commitment root

## 2. Два незалежних грошових потоки

Згідно з `protocol/REWARDS.md §1`, нарахування складаються з двох роздільних потоків.

### 2.1 Ринковий платіж (User → Worker)
`JobCost = output_tokens × PRICE_PER_TOKEN` (`REWARDS.md §6`, `types.rs:496-501`).
Під час settlement сума **списується з клієнта і зараховується owner-у воркера**;
нічого не чеканиться й не спалюється (`execution.rs:496-509`).

### 2.2 Протокольна винагорода (compute + capacity пули)
Чеканиться один раз на епоху під час її закриття (тільки governance-ключем),
бюджет `epoch_reward_budget` + недорозподілений залишок попереднього епохи
(`execution.rs:352-447`). Поділ 60% compute / 40% capacity
(`ADR-0004`, `types.rs:1091-1115`, `EpochRewardConfig::default()`).

## 3. Механізм нарахування — крок за кроком

### Крок 0. Genesis
`devnet-init` записує: validator set, genesis-акаунти, та `ProtocolParams`
(`coordinators`, `governance`, `price_per_token`, `epoch_reward_budget`,
`epoch_seconds`, `consensus_epoch_length`). Параметри валідуються
(`types.rs:808-855`) і фіксуються у genesis-commitment. Зміна → новий genesis.

### Крок 1. Реєстрація воркера (bond)
`Transaction::new_worker_bond(..., WorkerBondAction::Register{bond_amount, vram_gib, endpoint})`,
recipient = `system:worker_registry`. Виконання (`execution.rs:268-306`):
- `tx.amount` має дорівнювати `bond_amount`;
- `worker.stake += bond_amount` (checked);
- `worker.active = stake >= MIN_WORKER_BOND` (`MIN_WORKER_BOND = 100 MIR` = 100 000 000 базових одиниць);
- `owner_address = tx.sender` (адреса = хеш гібридного ключа власника; перша tx власника
  несе публічний ключ і реєструє його в `pk:<address>`, з 2026-12-05);
- `vram_gib`/`endpoint` оновлюються; id додається до `workers:all_ids`.
Сендер платить `bond_amount + fee` (checked_sub, `execution.rs:308-319`).

### Крок 2. Дозвіл на списання (allowance)
Клієнт підписує tx → `system:allowance` з payload `AllowanceAction{coordinator, amount}`
(`types.rs:680-691`). Виконання (`execution.rs:166-179`):
- `coordinator` — адреса координатора, чий гібридний ключ є у `ProtocolParams.coordinators`
  (інакше `None`);
- `amount` замінює поточний залишок (0 = revoke → ключ видаляється, `execution.rs:558-566`).
Сендер платить лише `fee` (`tx.amount == 0`).

### Крок 3. Settlement receipts (ринковий платіж + облік токенів)
`ComputeReceipt` містить `task_id, worker_id, client_address, coordinator_id,
coordinator (адреса), tokens_computed, client_cost, worker_reward, client_confirmed,
coordinator-підпис, worker-підпис`. Підписи гібридні Ed25519 + ML-DSA-65 (з 2026-12-05,
`docs/rpc-v1.md`, Accounts and signatures).
Мемплул/виконання перевіряє (`execution.rs:455-536`, умови у `types.rs:388-398`):
1. `coordinator` — адреса ключа з genesis coordinators;
2. coordinator-підпис дійсний цим ключем (мережа-прив’язаний `MIRASET:RECEIPT:SIGN:v4`);
3. `task_id` ще не settlements (anti-replay через `task:` + `local_tasks`);
4. воркер зареєстрований, `active`, `stake >= MIN_WORKER_BOND`, `owner_address` непорожній;
5. worker-підпис дійсний і зроблений ключем, зареєстрованим для `worker.owner_address`
   (окремий домен `MIRASET:RECEIPT:WORKER:v4` — coordinator-підпис не може його замінити);
6. `client_address` непорожній, lowercase, `client_confirmed == true`,
   `client != worker.owner_address` (забороняє wash-trade);
7. `cost = tokens_computed × price_per_token`; `client_cost == cost && worker_reward == cost`;
8. `allowance(client, coordinator) >= cost` → `remaining = allowed - cost`.

Усі перевірки до мутацій; при успіху (`execution.rs:519-535`):
- `client.balance -= cost`; `owner.balance += cost`;
- `allowance = remaining` (0 → delete);
- `worker.completed_tasks += 1`; `worker.epoch_tokens += tokens_computed`;
- `epoch.total_receipts += 1`; `epoch.total_tokens += tokens_computed`;
- `task:<id> = settled`.

### Крок 4. Фіналізація блоку консенсусом
Блок із tx+receipts проходить Chained HotStuff: `Prepare → PreCommit → Commit`
QC-ланцюжок, 3-chain commit rule (`ARCHITECTURE.md:165-172`). Лише після
фіналізації стан (баланси, allowance, workers, epoch) стає видимим у читаннях і
RPC. n = 3f+1, quorum = 2f+1; liveness потребує n ≥ 5 для crash-fault тестування
(`ARCHITECTURE.md:28`). `validate_block` перевіряє канонічність, timestamp
біля годинника, та `computed_state_root == payload.state_root`
(`chain_app.rs:604-641`).

### Крок 5. Закриття епохи = чеканка протокольної винагороди
Tx → `system:epoch_manager` від governance-ключа, payload = `epoch_id.to_be_bytes()`
(`execution.rs:352-376`). Умови:
- `is_governance(sender)`, `tx.amount == 0`;
- `now_secs >= epoch.start_timestamp + epoch_seconds` (раннє закриття відхиляється
  і на admission, і у виконанні — `tests/pocc_settlement.rs:268-288`);
- `epoch_id == current_epoch.epoch_id`.

Розподіл `EpochRewardConfig::default().try_distribute(budget, all_workers)`
(`types.rs:1130-1269`):
- `compute_pool = budget × 6000 / 10000`; `capacity_pool = budget - compute_pool`;
- workers сортуються детерміновано за `worker_id`;
- **Compute pool**: розподіляється пропорційно `epoch_tokens` серед `active` воркерів
  з `epoch_tokens > 0`. Остача іде останньому воркеру (remainder rule). Воркери, що
  unbond-нулися, не беруть участі (`types.rs:1162-1196`, підтверджено
  `tests/pocc_settlement.rs:358-417`);
- **Capacity pool**: `ScoreVal = U² × (V / V_cap)` з фіксованою точкою
  (`types.rs:1198-1223`). За замовчуванням `capacity_measured = false` → усі
  scores 0 → capacity pool повністю `undistributed` і rollover
  (`types.rs:1101-1102`, `REWARDS.md §5.2`);
- `undistributed = budget - Σ rewards` → переноситься у `next_epoch.reward_budget`
  (`execution.rs:440-445`).

Кредитування (`execution.rs:397-412`): `worker.rewards_accumulated += reward`;
`owner.balance += reward`.

Скидання епохи (`execution.rs:423-438`): `worker.epoch_tokens = 0` для всіх;
`unbonding` виплачується owner-у (bond залишається slashable до закриття —
`types.rs:1064-1067`).

## 4. Конкретний E2E сценарій з числами

Параметри тестового фікстуру (`tests/common/pocc.rs`): `price_per_token = 2`,
`epoch_reward_budget = 6_845`, `epoch_seconds = 1`, `FEE = 1`. Усі суми в стані — базові одиниці:
`1 MIR = 10^6` (з 2026-12-22). Production defaults: `price = 1 MIR` за токен (відкрите питання
власника), `budget = 6_845 MIR`, `epoch_seconds = 3_600`. Таблиця нижче рахує в умовних одиницях із
бондом 100, як до переходу на базові одиниці; у коді бонд — `100 MIR`, а баланси фікстури більші.

| # | Дія | Ефект на стан |
|---|---|---|
| 1 | Genesis: owner=10_000, governance=1_000, client=10_000; coordinator/governance ключі у `ProtocolParams` | — |
| 2 | Owner реєструє воркера `worker-h100`, bond=100, vram=80 | owner: 10_000 − 100 − 1(fee) = **9_899**; worker{stake:100, active:true, vram:80} |
| 3 | Client: `allow(coordinator, 2_000)` | client: 10_000 − 1(fee) = **9_999**; allowance=2_000 |
| 4 | Coordinator + worker підписують receipt `valid`, 40 токенів, клієнт підтвердив | валідний, потрапляє у блок |
| 5 | Блок фіналізується (3-chain) | client: 9_999 − 80 = **9_919**; owner: 9_899 + 80 = **9_979**; allowance=1_920; worker{completed:1, epoch_tokens:40}; epoch{receipts:1, tokens:40} |
| 6 | (Антагоністичні receipts: forged-coordinator, no-worker-sig, impostor, unregistered, inflated, cheap, no-client, unconfirmed, wash-trade, over-allowance) — усе відхиляється, стан незмінний | див. `tests/pocc_settlement.rs:82-180` |
| 7 | Governance закриває епоху 0 (після ≥1s block time) | compute_pool = 6_845×6000/10000 = **4_107**; capacity_pool = **2_738** (undistributed, capacity_measured=false — виплата capacity paused до ADR-0025). Один active worker з 40 токенами → compute share = 4_107 (remainder). owner: 9_979 + 4_107 = **14_086**; worker.rewards_accumulated=4_107; undistributed=2_738 |
| 8 | Епоха 1 стартує | budget₁ = 6_845 + 2_738 = **9_583**; epoch_tokens скинуто |

Очікування збігаються з `test_only_authorized_paid_worker_signed_receipts_settle` (кроки 2–6) та
`test_rewards_are_minted_only_by_governance_once_per_epoch` (rollover при нулі токенів:
`undistributed == EPOCH_REWARD_BUDGET`, `next budget == 2×`).

## 5. E2E тестовий ланцюжок (reference для `tests/`)

1. `Validator::init()` (`tests/common/e2e.rs`) → `devnet-init` з 1 валідатором.
2. `start` + `wait_healthy_with_height` → консенсенс фіналізує ≥1 блок.
3. RPC `POST /v1/txs` (transfer/worker-bond/allowance) → `accepted`/`admitted`.
4. RPC `POST /v1/receipts` → receipt admission; чекаємо `committed` через
   `/v1/blocks/latest` height.
5. Запити стану (`/v1/account`, `/v1/worker`, `/v1/epoch`) — читають лише
   фіналізований стан (R11).
6. Повторити для antagonist receipts → перевірити відхилення й незмінність стану.
7. Дочекатися `epoch_seconds` block time, надіслати governance `close_epoch` →
   перевірити `distribution`, `undistributed`, новий `reward_budget`, баланси.
8. Restart-валідація: kill → `start` → recovery (schema/version/ancestry,
   `ARCHITECTURE.md:93-98`) → перевірити незмінність стану й safety-state.

## 6. Перевірка на технічну точність

| Твердження сценарію | Джерело в коді / сховищі | Статус |
|---|---|---|
| Два роздільні грошові потоки | `REWARDS.md §1` | ✅ |
| `JobCost = tokens × price`; debit client / credit owner; без чеканки | `execution.rs:496-509`, `types.rs:388-398` | ✅ |
| Coordinator має бути у genesis `ProtocolParams.coordinators` | `execution.rs:460`, `types.rs:791-796` | ✅ |
| Worker-підпис перевіряється окремим доменом, не дорівнює coordinator-підпису | `types.rs:592-620`, `DOMAIN_RECEIPT_WORKER_SIGN_V3` | ✅ |
| Worker має бути active, bond ≥ 100, з owner-адресою | `execution.rs:471-481`, `types.rs:132` | ✅ |
| Anti-replay через `task:<id>` + `local_tasks` | `execution.rs:465-468,529-530` | ✅ |
| `client_confirmed`, непорожній lowercase client, client ≠ owner | `execution.rs:485-495` | ✅ |
| `client_cost == worker_reward == tokens × price` | `execution.rs:496-501` | ✅ |
| Allowance потрібен і декрементується; 0 → delete | `execution.rs:503-504,520-524,558-566` | ✅ |
| Чеканка винагороди лише governance-ключем, раз на епоху | `execution.rs:357-362`, тест `:221-263` | ✅ |
| Раннє закриття епохи відхиляється (admission + execution) | `execution.rs:365-372`, тест `:268-288` | ✅ |
| Поділ 60/40 (compute/capacity) | `types.rs:1091-1115`, ADR-0004 | ✅ |
| Compute pool ∝ epoch_tokens серед active з tokens>0 | `types.rs:1162-1196` | ✅ |
| Unbonded воркер не отримує compute reward; частка rollover | `types.rs:1162-1164`, тест `:358-417` | ✅ |
| Capacity pool: `ScoreVal = U² × (V/V_cap)`; `capacity_measured=false` → rollover | `types.rs:1198-1223,1101-1102`, `REWARDS.md §5.2` | ✅ |
| `undistributed` переноситься у `next reward_budget` | `execution.rs:440-445` | ✅ |
| Unbonding виплачується лише на закритті епохи (slashable до того) | `execution.rs:423-438`, `types.rs:1064-1067` | ✅ |
| Фіналізація = 3-chain HotStuff; QC ≠ automatic finality | `ARCHITECTURE.md:165-172,114` | ✅ |
| RPC розрізняє admission vs committed; readOnly finalized | `ARCHITECTURE.md:33`, `chain_app.rs:604-641` | ✅ |
| Checked-арифметика всюди у consensus-visible accounting (R04) | `execution.rs` (checked_add/sub/mul), `ARCHITECTURE.md:26` | ✅ |
| `state_root` перевіряється у validate_block | `chain_app.rs:632-640` | ✅ |

## 7. Відкриті/умовні позиції (не припускати реалізованим)

- **ADR-0013 (Sui-координатор) прийнято**, але settlement-реалізація на Sui Move
  у сховищі не реалізує цю специфікацію винагород (`REWARDS.md:21`). Поточний
  HotStuff-режим — experimental/devnet-only до ADR-0016.
- **Challenge window SOW §8 не реалізовано** — диспути йдуть через governance
  slashing (`types.rs:397-398`, `WorkerBondAction::Slash`, `execution.rs:325-346`).
- **Capacity pool** у проді не нараховується, поки не буде джерела signed
  measurements (`capacity_measured=false` за замовчуванням); entire pool rollover.
- **Reconfiguration validator set disabled** (R08) до окремого ADR.
- **BLS/threshold schemes** поза обсягом v1; aggregation ≠ threshold.

Усі числові приклади у §4 використовують тестові параметри фікстура; production
defaults відрізняються (`epoch_seconds=3600`, `price=1`).
