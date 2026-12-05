# Proposal: On-chain inference credits via a system creditor account + AiFinPay trusted proxy

**Status:** Proposed (engineering proposal in the repo ADR `proposal-*` series).
**Date:** 2026-12-02
**Author:** generated from repo + vault source review
**Protocol ADR candidate:** vault `protocol/decisions/NNNN-on-chain-credits.md`, next free number when created (0018 went to the post-quantum signatures ADR on 2026-12-05)
**Does NOT supersede:** ADR-0014 (AiFinPay PSP), ADR-0017 (inference credits on MSR-C), ADR-0013 (Sui settlement), ADR-0008 (crypto suite).
**Touches open gates:** OD-03, OD-04, OD-13, OD-15 (`docs/architecture-research/open-decisions.md`); ADR-0017 revisit trigger «on-chain representation of credit balances».

> **Не прийнято.** Цей документ — пропозиція для рев’ю та гейту. Жоден
> прийнятий ADR не змінюється тут мовчки. Реалізація можлив лише після
> прийняття протокольного ADR (on-chain credits) і гейту ARCHITECTURE (Architecture Gate:
> pending, `ARCHITECTURE.md:248`). Усі числові параметри — proposals, не
> затверджена економіка (AGENTS.md: заборонено вигадувати економічні параметри).
>
> **Застаріло з 2026-12-05:** прикладний рівень перейшов на гібридні підписи Ed25519 +
> ML-DSA-65 (`proposal-post-quantum-signatures.md` §10). Ключі issuer у `ProtocolParams` тепер
> гібридні, підпис — `MIRASET:TX:SIGN:v4`, адреса рахунку = SHA-256 хеш ключа. Формат MSR-C
> (`class ‖ 32B Ed25519`, ADR-0017) не відповідає новим адресам; vault ADR-0018 (Accepted 2026-12-05)
> замінює його на `class ‖ 32B address`. Посилання на Ed25519 і `v3` нижче треба переглянути перед
> реалізацією.

## 1. Контекст і проблема

На сьогодні прийнято (ADR-0014, ADR-0017, `DEVELOP_PAYMENT_SYSTEM.md`):

- Клієнт купує **inference credits** (не MIR, не transferable) через AiFinPay
  (fiat + crypto в одному PSP).
- Джерело істини для кредитів — **off-chain Postgres `credit_ledger`** у Payment
  Service, keyed by `client_address` типу **MSR-C** (`msrc1…`, Bech32m, class
  `0x01` + 32B Ed25519, ADR-0017).
- `miraset-chain` **не приймає webhooks і не є billing ledger**
  (`DEVELOP_PAYMENT_SYSTEM.md:61–62`). On-chain публікація grant — «пізніше,
  окремий epic».
- У поточній реалізації miraset-chain **жодна роль не може кредитувати клієнта**
  (див. `docs/stories/e2e-funds-accrual.md`): coordinator лише дебетує в межах
  allowance, governance чеканить винагороду лише worker owner-ам, клієнт
  кредитується лише genesis-алокацією та звичайними transfer-ами.

ADR-0017 явно залишає revisit-trigger: «on-chain representation of credit
balances (currently off-chain ledger by default)». Open-decisions OD-03/OD-04
фіксують це як гейт. Ця пропозиція — конкретизація того, як виглядатиме
**on-chain проекція кредитів**, коли гейт буде пройдено.

### Що пропонується (коротко)

1. Нова системна роль **credit issuer** (довірчений проксі-сервіс) у
   `ProtocolParams.credit_issuers`, genesis-fixed — як coordinators/governance.
2. Новий system-recipient `system:credit_mint` і tx-конструктор
   `Transaction::new_credit_grant(...)`.
3. Новий стан: `credit:balance:<msrc>`, `credit:grant:<receipt_id>` (anti-replay),
   `credit:supply` (audit).
4. Payment Service (вже існуючий off-chain компонент) після успішної верифікації
   AiFinPay webhook + JWT додаатково подає `system:credit_mint` tx на chain.
   Chain — **вторинна аудитована проекція**, не джерело істини.
5. Кредити **non-transferable**: жоден tx-тип не переміщує `credit:balance`
   між адресами.

## 2. Розподіл ролей і повноважень

| Роль | Що може з балансом клієнта (MIR) | Що може з кредитами клієнта | Джерело в коді/ADR |
|---|---|---|---|
| Coordinator (genesis `coordinators`) | Дебет у межах allowance (receipt) | Нічого | `execution.rs:460,485-509` |
| Governance (genesis `governance`) | Чеканка винагороди лише worker owner-ам | Нічого | `execution.rs:357-362,397-412` |
| **Credit issuer (genesis `credit_issuers`) — PROPOSED** | Нічого (MIR не рухає) | **Mint non-transferable credits на MSR-C після verified AiFinPay payment** | ця пропозиція, розширює `ProtocolParams` |
| Worker owner | Отримує MIR (payment + reward + unbonding) | Нічого | `execution.rs:404-409,432-436` |
| Будь-який акаунт | Transfer власних MIR | Нічого | `execution.rs:241-259` |
| Genesis | Початкові MIR-баланси | Початкові кредити (опц., за потреби) | `tests/common/e2e.rs` |

**Ключове розмежування:** credit issuer **не чеканить MIR** і **не дебетує
клієнта**. Він лише додає non-transferable credits на підтверджену AiFinPay-оплату.
MIR-грошовий поток (receipt settlement) залишається незачепленим у v1 (див. §6).

## 3. Протокольні зміни (grounded у існуючому патерні)

### 3.1 `ProtocolParams` (genesis-fixed, `src/core/types.rs:707-730`)

Додати поле (serde — у кінці, як вимагає `types.rs:705-706`):

```rust
/// Trusted payment-proxy service keys (hex) allowed to mint inference credits
/// on verified AiFinPay payments (PROPOSED protocol ADR, on-chain credits). Genesis-fixed.
#[serde(default)]
pub credit_issuers: Vec<String>,
```

`ProtocolParams::validate()` (`types.rs:808-855`) розширити: кожен ключ —
32-byte hex Ed25519 (вже існуюча логіка для coordinators/governance); унікальність
within/across roles (вже існуючий патерн `types.rs:825-853`); `credit_issuers`
не перетинається з coordinators/governance. **Genesis-breaking change** — нове
поле змінює genesis-hash усіх існуючих chain (тому лише до прийняття ADR + новий
genesis).

### 3.2 Домени підписів (ADR-0008, `types.rs:9-23`)

```rust
pub const DOMAIN_CREDIT_GRANT_SIGN_V1: &[u8] = b"MIRASET:CREDIT:GRANT:SIGN:v1";
pub const DOMAIN_CREDIT_GRANT_COMMIT_V1: &[u8] = b"MIRASET:CREDIT:GRANT:COMMIT:v1";
```

Issuer підписує tx під стандартним `MIRASET:TX:SIGN:v4` (chain-ідентичність).
`CreditGrantAction` окремо комітиться під `MIRASET:CREDIT:GRANT:COMMIT:v1` для
audit/receipt-якорення (аналогічно `ComputeReceipt::commitment_hash`).

### 3.3 Action і tx-конструктор

```rust
/// Payload of a `system:credit_mint` tx (PROPOSED protocol ADR, on-chain credits): the issuer mints
/// `amount` non-transferable inference credits on `client_address` (MSR-C),
/// idempotent per AiFinPay `receipt_id`. MIR is NOT moved (tx.amount == 0).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreditGrantAction {
    /// MSR-C client address, Bech32m HRP `msrc`, class 0x01 + 32B Ed25519 (ADR-0017; vault
    /// ADR-0018, Accepted 2026-12-05: class 0x01 + 32B address hash).
    pub client_address: String,
    /// Inference credits (1 credit = 1000 T1-equiv output-token units, ADR-0017).
    pub amount: u64,
    /// AiFinPay receipt_id — anti-replay key (one grant per receipt).
    pub receipt_id: String,
    /// Optional payment reference / memo for audit (tx_ref, network, etc.).
    #[serde(default)]
    pub payment_ref: String,
}
```

`Transaction::new_credit_grant(issuer, nonce, fee, action)` → recipient
`system:credit_mint`, amount `0`, payload = `action.to_bytes()`. Підпис
issuer-ключем через `sign_with(network)`.

**Batch-варіант (розподіл кредитів):** один tx може нести `Vec<CreditGrantAction>`
(обмежено `MAX_BLOCK_BYTES = 8 MiB`, `chain_app.rs:23`), кожен entry з власним
`receipt_id`-anti-replay. Це дозволяє проксі батчити багато AiFinPay-receipts у
один on-chain tx, зберігаючи per-receipt ідемпотентність.

### 3.4 Стан (нові ключі, `KVStore`)

| Ключ | Значення | Призначення |
|---|---|---|
| `credit:balance:<msrc_lower>` | `u64` (be) | Non-transferable inference credit balance |
| `credit:grant:<receipt_id>` | `settled` | Anti-replay: один grant на AiFinPay receipt |
| `credit:supply` | `u64` (be) | Загальна кількість when-minted credit (audit cap) |
| `params:protocol` | `ProtocolParams` (+`credit_issuers`) | Розширення існуючого |

Helpers (у стилі `MirasetApp::account_key/worker_key/allowance_key`):
`credit_balance_key(msrc)`, `credit_grant_key(receipt_id)`, `read_credit_balance`,
`read_credit_supply`.

### 3.5 Виконання `apply_credit_grant` (новий arm у `apply_transaction`, `execution.rs:205-213`)

Аналогічно `apply_allowance`/`apply_epoch_rollover` — усі перевірки до мутацій,
checked-арифметика (R04, `ARCHITECTURE.md:26`):

1. `tx.recipient == "system:credit_mint" && !tx.payload.is_empty()` (через
   `is_system_call`, `execution.rs:586-592`);
2. sender ∈ `ProtocolParams.credit_issuers` (`is_credit_issuer`, новий метод у
   стилі `is_coordinator`, `types.rs:791-796`);
3. tx-підпис дійсний (network-bound `MIRASET:TX:SIGN:v4`, `verify_signature`);
4. `tx.amount == 0` (кредити — не MIR-рух);
5. `client_address` валідний MSR-C: Bech32m decode, HRP `msrc`, class byte
   `0x01`, 32B Ed25519 pubkey + `VerifyingKey::from_bytes` (ADR-0008); lowercase
   hex-еквівалент як key (патерн `execution.rs:300,489,594`);
6. `receipt_id` не у `credit:grant` (anti-replay, через `local_credit_grants`
   у `BlockExecution` — аналогічно `local_tasks`, `execution.rs:465-468`);
7. `amount > 0`; `credit:balance[msrc] = checked_add(amount)`;
   `credit:supply = checked_add(amount)` (overflow → reject);
8. on success: write `credit:balance`, `credit:grant[receipt_id]=settled`,
   `credit:supply`.

`BlockExecution::finish` (`execution.rs:539-581`) записує `credit:*` у
детермінованому BTreeMap-порядку разом з іншими; `state_root` охоплює нові ключі
(R04, `compute_state_commitment`, `types.rs:114-129`).

### 3.6 RPC (`src/rpc/`)

- `POST /v1/txs` — прийом `system:credit_mint` tx (нова system-категорія
  admission; admission ≠ committed, R11, `ARCHITECTURE.md:33`);
- `GET /v1/credits/<msrc>` — finalized credit balance (лише після 3-chain
  commit, як і інші читання);
- `GET /v1/credits/<msrc>/grants/<receipt_id>` — статус grant (для
  reconciliation).

## 4. Довірчений проксі-сервіс (Payment Service → chain bridge)

Існуючий off-chain Payment Service (`DEVELOP_PAYMENT_SYSTEM.md`) залишається
**джерелом істини**. Додається лише bridge-крок:

```
AiFinPay ──receipt.settled──▶ Payment Service
   │  (1) verify HMAC + receipt JWT (EdDSA, kid, aud=merchant_id, exp, receipt_id)
   │  (2) atomic DB: payments + credit_ledger + entitlement_grants + outbox
   │      (source of truth; idempotent by event_id AND credit_ledger.reference=receipt_id)
   ▼
Payment Service (as credit_issuer)
   │  (3) submit system:credit_mint tx to miraset-chain RPC
   │      payload: CreditGrantAction{client_address, amount, receipt_id}
   │      signed by credit_issuer key (HSM/threshold custody — OD-05)
   ▼
miraset-chain (HotStuff 3-chain finality)
   │  (4) apply_credit_grant validates issuer, MSR-C, anti-replay, checked math
   │      → credit:balance[msrc] += amount; credit:grant[receipt_id]=settled
   ▼
RPC /v1/credits/<msrc>  (secondary, auditable projection)
```

### 4.1 Чому chain — проекція, а не джерело

- ADR-0014/0017 фіксують off-chain ledger як джерело; webhooks PSP іде до
  Payment Service, не на chain (`DEVELOP_PAYMENT_SYSTEM.md:61-62`).
- Chain не має прямого доступу до AiFinPay/JWT-верифікації; вона довіряє
  **підпису credit_issuer**, чий ключ революється через новий genesis (fail-closed,
  без runtime rotation у v1 — узгоджено з R08 static committee).
- Reconciliation job (вже потрібен за `DEVELOP_PAYMENT_SYSTEM.md:83`): порівнює
  `credit:balance[msrc]` (chain) з `Σ credit_ledger` (Postgres) per MSR-C.
  Mismatch → alert + DLQ replay, **без auto-correction** (fail-closed per
  `ARCHITECTURE.md:88-98`).

### 4.2 Ідемпотентність на двох осях

- **PSP delivery:** `webhook_events.event_id` dedup (Payment Service).
- **Grant:** `credit_ledger.reference = receipt_id` (Postgres) AND
  `credit:grant:<receipt_id>` (chain). Дубль webhook → 200 без повторного grant
  off-chain; дубль tx на chain → reject по `credit:grant` (anti-replay).

### 4.3 Відмова/outage

- Chain outage: Payment Service продовжує grant з Postgres (джерело істини);
  bridge наздоганяє батчем після відновлення (§3.3 batch-варіант). Admission
  behavior під outage — OD-16 (reject/bounded accept/degrade).
- Issuer key compromise: emergency genesis rotation (новий `credit_issuers`);
  compromised key minted credits залишаються (нема slash-у для issuer у v1 —
  open item §7). Fail-closed.
- AiFinPay retry вичерпано (5 спроб за ~5 хв, `DEVELOP_PAYMENT_SYSTEM.md:83`):
  reconciliation job `GET /v1/merchants/:id/receipts` підхоплює втрачене
  off-chain; bridge-крок іде після успішного off-chain grant.

## 5. E2E сценарій нарахування кредитів

Параметри (proposal, не accepted): `1 credit = 1000 T1-equiv output-token units`
(ADR-0017). Приклад: клієнт купує 500 credits за USDC у мережі Polygon (Amoy
testnet), ціна фіксована в AiFinPay order.

| # | Дія | Ефект |
|---|---|---|
| 1 | Genesis: `credit_issuers = [payment_proxy_pubkey]`; MSR-C `msrc1…alice` (без on-chain MIR) | — |
| 2 | Alice ініціює checkout в AiFinPay (USDC, Polygon), `order.client_address = msrc1…alice`, `resource` унікальний для order | AiFinPay `payment_intent` |
| 3 | AiFinPay фіналізує платіж → `receipt.settled` webhook → Payment Service: HMAC ok, JWT ok (aud, exp, receipt_id, payer, amount), amount=500 credits equivalent | Postgres: `payments` + `credit_ledger(+500)` + `entitlement_grants` + outbox (atomic) — **джерело істини** |
| 4 | Payment Service (credit_issuer) подає `system:credit_mint` tx: `CreditGrantAction{msrc1…alice, 500, receipt_id="r_abc", payment_ref="usdc:0x…/amoy"}` | mempool admit → leader include |
| 5 | HotStuff 3-chain finalizes block | `apply_credit_grant`: issuer ok, MSR-C ok, `r_abc` не replayed, checked `500+` → `credit:balance[alice]=500`, `credit:grant[r_abc]=settled`, `credit:supply+=500` |
| 6 | Дубль webhook від AiFinPay | Payment Service: 200, без другого Postgres-grant (reference=`r_abc`); дубль tx на chain → reject по `credit:grant[r_abc]` |
| 7 | `GET /v1/credits/msrc1…alice` → `500` (finalized) | reconciliation: chain 500 == Postgres 500 ✅ |
| 8 | Alice тратить credits на inference | **out of scope v1** — див. §6 (credit-debit у receipt не підключено у цій пропозиції) |

## 6. Зв’язок із існуючим settlement (`apply_receipt`) — OPEN

Поточна `apply_receipt` (`execution.rs:455-536`) дебетує `AccountState.balance`
клієнта (MIR-еквівалент) і кредитує `owner.balance` воркера. ADR-0017 каже:
клієнт споживає **credits**, не MIR. Це **невирішений** design-gap (OD-03/OD-13):

- **Option A (credits як customer-spend unit):** `apply_receipt` дебетує
  `credit:balance[client]` замість/поруч із `AccountState.balance`. Worker
  отримує MIR через `owner.balance`. Вимагає credit→MIR конвертації або
  treasury-funding — **не визначено** (OD-13). Змінює ринковий платіж REWARDS §6.
- **Option B (credits parallel, не підключені до settlement у v1):** credits
  minted on-chain тепер; settlement далі дебетує MIR-balance. Підключення
  credit-debit у receipt — пізніша фаза. Узгоджено з «on-chain — пізніше».

**Ця пропозиція обирає Option B як v1 scope** (мінімально інвазивна, не чіпає
прийнятий ринковий платіж). Option A лишається окремим рішенням (OD-13) і
потребує власного ADR, бо зачіпає REWARDS §6 формулу.

## 7. Open items / гейти (не припускати розв’язаними)

- **Протокольний ADR on-chain credits** має пройти Proposed→Accepted у vault `protocol/decisions/`; не
  редагувати ADR-0014/0017 (supersede-only, `decisions/README.md:17,50`).
- **OD-01:** ADR-0016 (HotStuff) ще Proposed; on-chain creditor живе на тій
  chain, що стане канонічною після OD-01. Пропозиція написана проти HotStuff-шляху
  репо, але chain-agnostic за концепцією.
- **OD-05:** custody credit_issuer-ключа (HSM/threshold/recovery) — окремий
  security ticket; у v1 genesis-fixed, без runtime rotation.
- **OD-13:** credit unit, tiers/quotas, refund/chargeback — не визначено тут.
  Refund = новий grant з negative? чи окремий `system:credit_burn`? —
  **proposal: окремий `system:credit_burn` tx (issuer-only, anti-replay by
  refund_id), не negative grant.** Потребує ADR.
- **OD-15:** точний AiFinPay event-контракт + merchant eligibility — тут лише
  посилається на `DEVELOP_PAYMENT_SYSTEM.md` §32 (webhook headers, JWT).
- **OD-16:** admission behavior під chain outage.
- **AML hold:** `DEVELOP_PAYMENT_SYSTEM.md:55` — fail-closed `pending_review`
  без grant до resolve. Bridge-крок іде лише після resolve (не з hold).
- **Issuance cap:** `credit:supply` — audit-only чи hard cap? **proposal:
  audit-only у v1; hard cap = окреме економічне рішення** (не вигадувати тут).
- **Slash for issuer fraud:** у v1 нема (на відміну від worker `Slash`). Mitig: 
  genesis rotation + off-chain legal/compliance. Виноситься як open item.
- **BLS/threshold signing для issuer:** поза обсягом; issuer — Ed25519 single-sig
  (ADR-0008), threshold-custody — off-chain.

## 8. Технічна точність — відповідність існуючому коду

| Елемент пропозиції | Аналог у коді | Статус |
|---|---|---|
| Genesis-fixed role у `ProtocolParams` | `coordinators`, `governance` (`types.rs:710-714`) | ✅ reuse патерн |
| `is_credit_issuer` | `is_coordinator`/`is_governance` (`types.rs:791-803`) | ✅ |
| Ключ-валідація (32B hex Ed25519, унікальність) | `ProtocolParams::validate` (`types.rs:825-853`) | ✅ |
| system-recipient dispatch | `apply_transaction` match (`execution.rs:205-213`) | ✅ |
| `is_system_call` розширення | `execution.rs:586-592` | ✅ |
| Anti-replay via `:<id>` + local set | `task:<id>` + `local_tasks` (`execution.rs:465-468,529-530`) | ✅ |
| Checked-арифметика до мутацій | увесь `execution.rs` (R04) | ✅ |
| State commitment охоплює нові ключі | `compute_state_commitment` (`types.rs:114-129`) | ✅ |
| RPC admission ≠ committed | R11 (`ARCHITECTURE.md:33`) | ✅ |
| 3-chain finality перед видимістю | `ARCHITECTURE.md:165-172` | ✅ |
| Credits ≠ MIR, non-transferable, MSR-C | ADR-0017 (`:40-46`) | ✅ |
| AiFinPay webhook + JWT verification | `DEVELOP_PAYMENT_SYSTEM.md:32-34` | ✅ |
| Payment Service — джерело істини | ADR-0014, ADR-0017, `DEVELOP_PAYMENT_SYSTEM.md:61-62` | ✅ |
| Genesis-breaking change потребує новий genesis | `types.rs:704-706` (serde field order) | ✅ |

## 9. Посилання

- `protocol/decisions/0014-payments-aifinpay.md` (Accepted) — AiFinPay PSP, off-chain credit ledger
- `protocol/decisions/0017-inference-credits-msr-c-client-address.md` (Accepted) — credits on MSR-C, revisit trigger on-chain
- `protocol/decisions/0013-hybrid-sui-coordinator.md` (Accepted) — Sui settlement
- `protocol/decisions/0016-permissioned-hotstuff-network.md` (Proposed) — HotStuff direction
- `protocol/REWARDS.md §1,§6` — two money flows, JobCost formula
- `DEVELOP_PAYMENT_SYSTEM.md` — off-chain Payment Service spec (repo root)
- `docs/architecture-research/open-decisions.md` — OD-03/04/13/15/16
- `docs/stories/e2e-funds-accrual.md` — поточний механізм нарахування (без кредитування клієнта)
- `ARCHITECTURE.md` — R04 (checked arithmetic), R08 (static roles), R11 (RPC), §Approval (gate pending)
- `src/core/types.rs`, `src/app/chain_app/execution.rs` — патерни system-roles/anti-replay/checked-math
