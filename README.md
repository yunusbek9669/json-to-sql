# UAQ Engine — To'liq Qo'llanma

> **Universal Adaptive Query Engine** — Rust tilida yozilgan, JSON so'rovlardan xavfsiz PostgreSQL so'rovlarini avtomatik generatsiya qiluvchi yuqori unumdorli kutubxona.

---

## Mundarija

- [Tizimga Umumiy Nazar](#tizimga-umumiy-nazar)
- [Backend Qo'llanmasi](#backend-qollanmasi)
  - [1. Integratsiya (FFI)](#1-integratsiya-ffi)
  - [2. Whitelist — Xavfsizlik Qatlami](#2-whitelist--xavfsizlik-qatlami)
  - [3. Relations — Avtomatik JOIN](#3-relations--avtomatik-join)
  - [4. Macros — Qayta Ishlatiluvchi Shablonlar](#4-macros--qayta-ishlatiluvchi-shablonlar)
  - [5. Tizim Introspeksiyasi (@info)](#5-tizim-introspeksiyasi-info)
  - [6. @operation — Yozish Operatsiyalari](#6-operation--yozish-operatsiyalari)
  - [7. Xavfsizlik Modeli](#7-xavfsizlik-modeli)
- [Frontend Qo'llanmasi](#frontend-qollanmasi)
  - [1. So'rov Strukturasi](#1-sorov-strukturasi)
  - [2. @source — Manba va Filtrlar](#2-source--manba-va-filtrlar)
  - [3. @fields — Maydonlar](#3-fields--maydonlar)
  - [4. Ichma-ich So'rovlar](#4-ichma-ich-sorovlar)
  - [5. Maxsus Maydon Funksiyalari](#5-maxsus-maydon-funksiyalari)
  - [6. Amaliy Misollar](#6-amaliy-misollar)
- [Chiqish Formati](#chiqish-formati)
- [Cheklovlar va Xatolar](#cheklovlar-va-xatolar)
- [Fayl Ma'lumotlarini Base64 ga Aylantirish](#fayl-malumotlarini-base64-ga-aylantirish)
- [Barcha Integratsiya Tillari](#barcha-integratsiya-tillari)
- [Build va O'rnatish](#build-va-ornatish)
- [Best Practices](#best-practices)

---

## Tizimga Umumiy Nazar

```
Frontend JSON  →  uaq_parse()  →  SQL + params  →  PostgreSQL  →  JSON natija
```

1. **Frontend** deklarativ JSON yuboradi
2. **Backend middleware** `uaq_parse(json, whitelist, relations, macros)` chaqiradi
3. **UAQ Engine** xavfsiz, parametrlangan SQL qaytaradi
4. **Backend** tayyor SQL ni prepared statement orqali bazaga yuboradi

---

## Backend Qo'llanmasi

### 1. Integratsiya (FFI)

#### C API

```c
// SQL va params generatsiya
char* uaq_parse(
    const char* json_input,      // Frontenddan kelgan JSON
    const char* whitelist_json,  // Xavfsizlik konfiguratsiyasi
    const char* relations_json,  // Jadvallararo JOIN yo'llari
    const char* macros_json      // Ixtiyoriy (null bo'lishi mumkin)
);

// Bazadan kelgan JSON ichidagi fayl yo'llarini base64 ga o'girish
char* uaq_inject_base64_files(
    const char* json_result,
    const char* root_files_path,
    const char* trigger_prefix
);

// Xotirani tozalash — MAJBURIY!
void uaq_free_string(char* s);
```

> ⚠️ `uaq_parse()` va `uaq_inject_base64_files()` dan qaytgan har bir `char*` uchun `uaq_free_string()` chaqirish **majburiy**.

#### PHP

```php
$ffi = \FFI::cdef("
    char* uaq_parse(const char* json, const char* wl, const char* rels, const char* macros);
    char* uaq_inject_base64_files(const char* json, const char* path, const char* prefix);
    void  uaq_free_string(char* s);
", __DIR__ . '/libjson_to_sql.so');

$raw    = $ffi->uaq_parse($jsonInput, $whitelist, $relations, null);
$result = json_decode(\FFI::string($raw), true);
$ffi->uaq_free_string($raw);

if (!$result['isOk']) {
    throw new \RuntimeException($result['message']);
}

$stmt = $pdo->prepare($result['sql']);
$stmt->execute($result['params']);
$data = $stmt->fetchColumn();          // JSON string
```

#### Python

```python
import ctypes, json

lib = ctypes.CDLL('./libjson_to_sql.so')
# c_void_p — kutubxona bergan ko'rsatkichning o'zi kerak: c_char_p nusxa qaytaradi va
# uaq_free_string boshqa xotirani bo'shatib, jarayonni yiqitadi.
lib.uaq_parse.restype        = ctypes.c_void_p
lib.uaq_free_string.argtypes = [ctypes.c_void_p]

ptr    = lib.uaq_parse(json_in.encode(), wl.encode(), rels.encode(), None)
result = json.loads(ctypes.string_at(ptr).decode())
lib.uaq_free_string(ptr)
```

#### Node.js (ffi-napi)

```js
const ffi  = require('ffi-napi');
const ref  = require('ref-napi');

// 'pointer' — 'string' nusxa qaytaradi va asl xotirani bo'shatib bo'lmaydi
const lib = ffi.Library('./libjson_to_sql.so', {
  uaq_parse:       ['pointer', ['string','string','string','string']],
  uaq_free_string: ['void',    ['pointer']],
});

const ptr    = lib.uaq_parse(jsonInput, whitelist, relations, null);
const result = JSON.parse(ref.readCString(ptr, 0));
lib.uaq_free_string(ptr);
```

---

### 2. Whitelist — Xavfsizlik Qatlami

Whitelist frontendga **qaysi jadval va ustunlar ko'rinishi**ni belgilaydi. Format: `"haqiqiy_jadval:alias"`.

#### 2.1. Oddiy ruxsat ro'yxati

```json
{
  "employee:emp":                        ["id", "first_name", "last_name", "status", "birthday"],
  "employee_education:edu":              ["id", "status", "end_year", "diploma_type_name"],
  "shtat_department_basic:departmentBasic": ["*"]
}
```

- `["*"]` — barcha ustunlarga ruxsat (frontend haqiqiy ustun nomlarini ishlatadi)
- Alias (`emp`) — frontend faqat shu nom orqali murojaat qiladi; haqiqiy nom (`employee`) yashiriladi
- Whitelist'da yo'q jadval yoki ustundan `isOk: false` xatolik qaytaradi

#### 2.2. Mapping — Virtual va Qayta Nomlangan Maydonlar

Haqiqiy DB ustun nomlarini yashirish yoki SQL ifodalarini virtual maydon sifatida taqdim etish:

```json
{
  "employee:emp": {
    "id":        "id",
    "full_name": "CONCAT(last_name, ' ', first_name)",
    "birthDay":  "TO_CHAR(TO_TIMESTAMP(birthday), 'DD.MM.YYYY')",
    "age":       "EXTRACT(YEAR FROM AGE(TO_TIMESTAMP(birthday)))",
    "status":    "status"
  },
  "shtat_department_basic:departmentBasic": {
    "id":           "id",
    "name":         "name_uz",
    "status":       "status",
    "has_children": "EXISTS(SELECT 1 FROM shtat_department_basic WHERE parent_id = departmentBasic.id)",
    "is_active":    "CASE WHEN status = 1 THEN true ELSE false END"
  },
  "structure_organization:org": {
    "unique": "id",
    "title":  "name_uz",
    "active": "status"
  }
}
```

**Qanday ishlaydi:**

| Frontend yozadi                       | SQL da aylanadi                                          |
|---------------------------------------|----------------------------------------------------------|
| `emp.full_name`                       | `CONCAT(employee.last_name, ' ', employee.first_name)`   |
| `emp.birthDay`                        | `TO_CHAR(TO_TIMESTAMP(employee.birthday), 'DD.MM.YYYY')` |
| `org[active: 1]`                      | `WHERE structure_organization.status = :p1`              |
| `departmentBasic[has_children: true]` | `WHERE EXISTS(...) = :p1`                                |

> **Muhim:** Virtual maydonlar `@source` filtri sifatida ham ishlatiladi — frontend oddiy ustundek yozadi.

#### 2.3. Expression Tip Aniqlash (@info da ko'rinadi)

| SQL Ifoda boshlanishi         | Qaytariladigan tip  |
|-------------------------------|---------------------|
| `EXISTS(...)`, `NOT EXISTS`, `... THEN true/false`, `::boolean` | `boolean` |
| `::integer`, `::bigint` …     | `integer`           |
| `CONCAT`, `TO_CHAR`, `UPPER`, `TRIM`, `REPLACE` …(…) | `character varying` |
| `EXTRACT`, `LENGTH`, `POSITION`, `COUNT`, `SUM`, `AVG`, `MIN`, `MAX` …(…) | `numeric` |
| `TO_TIMESTAMP`, `TO_DATE`, `NOW`, `CURRENT_DATE` … | `timestamp` |
| `JSON_BUILD_OBJECT`, `JSONB_AGG` …(…) | `json`  |
| `ARRAY_AGG`, `ARRAY[...]`     | `array`             |
| Boshqa ifoda                  | `virtual`           |
| Oddiy ustun                   | bazadagi haqiqiy tip (`information_schema`) |

#### 2.4. Qatorlar Filtri — Kalitdagi `[...]`

Whitelist kaliti mijoz **qaysi qatorlarni** ko'ra olishini ham cheklaydi:

```json
{
  "employee:emp[status: 1]":               ["id", "full_name"],
  "employee_education:edu[deleted: 0, $order: end_year DESC]": ["id", "end_year"]
}
```

- Filtr `@source` operatorlari bilan yoziladi (`status: 1`, `type: !: 0`, `id: > 0`, `deleted_at: null`);
  maydon — **haqiqiy ustun nomi** (ishonchli SQL, mapping qo'llanmaydi).
- `$order` — standart tartib; mijozning `$order` i undan ustun.
- Filtr jadvalni o'qiydigan **har bir** SQL'ga qo'shiladi va mijoz uni bekor qila olmaydi
  (`AND` bilan, `$or` ham tashqarida qoladi): node'ning o'zi, `total`, ichma-ich ro'yxat,
  lokal aggregat subquery'si, `parents()` rekursiyasi (yashirin ajdod zanjirni to'xtatadi) va
  BFS orqali o'tiladigan oraliq jadval.
- Bu **statik** cheklov. Foydalanuvchiga bog'liq doira (masalan "faqat o'z bo'limi") uchun
  backend har so'rovga o'z whitelist'ini yasashi yoki shunday jadvalni mijozga umuman bermasligi kerak.

---

### 3. Relations — Avtomatik JOIN

Jadvallar orasidagi bog'lanishni **bir marta** yozasiz — Engine kerak bo'lganda avtomatik JOIN quradi.

#### 3.1. Relation Formati

```
"alias1 OPERATOR alias2[:rel_nomi]": "@join @table ON @1.ustun = @2.ustun [AND ...]"
```

| Kalit operator | SQL JOIN turi | Izoh                    |
|----------------|---------------|-------------------------|
| `->`           | LEFT JOIN     | alias1 dan alias2 ga    |
| `<-`           | RIGHT JOIN    | alias1 dan alias2 ga    |
| `-><-`         | INNER JOIN    | ikki tomonlama majburiy |
| `<->`          | FULL JOIN     | ikki tomonlama to'liq   |

| Placeholder | Ma'nosi                                        |
|-------------|------------------------------------------------|
| `@join`     | Operatorga mos JOIN nomi (LEFT JOIN va h.k.)   |
| `@table`    | Child jadvalning haqiqiy nomi (AS alias bilan) |
| `@1`        | Kalitdagi birinchi (parent) alias              |
| `@2`        | Kalitdagi ikkinchi (child) alias               |

```json
{
  "emp->dept":                "@join @table ON @2.employee_id = @1.id",
  "dept->deptBasic":          "@join @table ON @2.id = @1.department_basic_id",
  "deptBasic<->org":          "@join @table ON @1.organization_id = @2.id",
  "deptBasic<->innerOrg":     "@join @table ON @1.command_organization_id = @2.id",
  "emp->education":           "@join @table ON @2.employee_id = @1.id AND @2.status = 1",
  "emp->positionBasic:admin": "@join @table ON @2.employee_id = @1.id AND @2.type = 'admin'"
}
```

#### 3.2. Bir Jadvalga Ikki Xil Aloqa (`:rel_nomi`)

Bir xil jadval juftligiga bir necha xil usulda ulanish kerak bo'lsa, relation nomiga `:suffix` qo'shing:

```json
{
  "emp->positionBasic":       "@join @table ON @2.employee_id = @1.id",
  "emp->positionBasic:admin": "@join @table ON @2.employee_id = @1.id AND @2.type = 'admin'"
}
```

Frontend `$rel: admin` deb aniq relation tanlaydi:
```json
{ "@source": "positionBasic[$rel: admin, status: 1]" }
```

#### 3.3. Bitta Haqiqiy Jadval — Ikki Alias

```json
// Whitelist
{
  "structure_organization:org":      { "id": "id", "name": "name_uz" },
  "structure_organization:innerOrg": { "id": "id", "name": "name_uz" }
}

// Relations
{
  "deptBasic->org":      "@join @table ON @1.viloyat_id = @2.id",
  "deptBasic->innerOrg": "@join @table ON @1.tuman_id = @2.id"
}
```

#### 3.4. Auto-Path — BFS Orqali Yo'l Topish

To'g'ridan-to'g'ri `emp → org` relation bo'lmasa ham Engine grafdan eng qisqa yo'lni topadi:

```
emp → dept → deptBasic → org   (3 oraliq jadval avtomatik JOIN qilinadi)
```

Frontend faqat `"@source": "org"` deb yozadi — oraliq jadvallar haqida bilishi shart emas.

---

### 4. Macros — Qayta Ishlatiluvchi Shablonlar

Tez-tez takrorlanadigan murakkab so'rovlarni oldindan tayyorlab, frontend tomonidan parameter bilan chaqirish mumkin.

#### Ta'rif (Backend)

```json
{
  "activeEmployee": {
    "@source": "emp[status: 1]",
    "@fields": {
      "id":        "id",
      "full_name": "full_name",
      "birthDay":  "birthDay",
      "jshshir":   "jshshir"
    }
  },

  "currentPosition": {
    "@source": "departmentStaffPosition[status: 1, is_current: true]",
    "@fields": {
      "id":         "id",
      "begin_date": "start_time"
    },
    "ishJoyi": {
      "@source": "departmentBasic[status: 1]",
      "@flatten": true,
      "@fields":  ["*"]
    }
  }
}
```

#### Ishlatish (Frontend)

```json
// To'g'ridan-to'g'ri
{ "@data[]": { "@source": "activeEmployee" } }

// Qo'shimcha filtr bilan
{ "@data[]": { "@source": "activeEmployee[$limit: 20, $order: id DESC]" } }

// Macro'ni kengaytirib
{
  "@data": {
    "@source": "activeEmployee[id: 42]",
    "@fields": {
      "id":        "id",
      "full_name": "full_name"
    },
    "positions[]": {
      "@source": "currentPosition[$limit: 5]"
    }
  }
}
```

---

### 5. Tizim Introspeksiyasi (@info)

Frontend uchun qaysi jadvallar, maydonlar va tiplar mavjudligini ko'rsatadi. Engine bazaga
**so'rov yubormaydi** — `sql` qaytaradi, uni backend bajaradi (`params` = `null`).

| Element | Ma'nosi |
|---|---|
| `@tables[*]` | Whitelist'dagi barcha jadvallar |
| `@tables[emp, edu]` | Faqat shu aliaslar |
| `@tables[employee~]` | `employee` bilan boshlanadigan barcha aliaslar (prefiks) |
| `@relations` | Relation kalitlari (`@tables[...]` bilan birga — faqat o'sha jadvallarni bog'laydiganlari) |

Yalang `"@tables"` (qiymatsiz) — xato: `@tables requires a value ...`.

```json
{ "@info": ["@tables[*]", "@relations"] }
```

SQL ni bazaga yuborib natija olasiz:
```json
{
  "tables": {
    "emp": {
      "id":           "integer",
      "full_name":    "character varying",
      "birthDay":     "character varying",
      "has_children": "boolean"
    }
  },
  "relations": ["emp->dept", "dept->deptBasic", "deptBasic->org"]
}
```

---

### 6. @operation — Yozish Operatsiyalari

`@operation` — ma'lumotlarni **yozish** (INSERT / UPDATE) uchun mo'ljallangan endpoint. `@data` kabi SQL generatsiya **qilmaydi** — buning o'rniga whitelist orqali tekshirilgan, real ustun nomlariga moslangan tayyor ma'lumot strukturasini qaytaradi. Backend shu natijadan foydalanib o'z prepared statement larini tuzadi.

> **Qiymatlar — ma'lumot, SQL emas.** Ustun nomlari whitelist bo'yicha tekshiriladi va oddiy identifikator (`[A-Za-z_][A-Za-z0-9_]*`) bo'ladi; qiymatlar esa (`'`, `;`, `--` bo'lsa ham) o'zgarmay qaytadi. Ularni **faqat bind parametr** sifatida ishlating — hech qachon SQL matniga qo'shmang.

#### 6.1. So'rov Formati

```
"@source_string": { "virtual_col": value, ... }
```

- **Filtrsiz** `@source` → `insert` ro'yxatiga tushadi
- **Filtri bor** `@source` → `update` ro'yxatiga tushadi (filter alohida ajratiladi)
- Whitelist'da **yo'q ustun** (yoziladigan maydonda) → `rejected` ro'yxatiga tushadi (xatolik chiqarmaydi)
- **Filtr faqat tenglik** (`id: 42`, `code: 'a,b'`): u backendda `WHERE col = value` bo'ladi.
  Boshqa operator (`>`, `in`, `..`, `~`, `null`), `$or` yoki whitelist'da yo'q filtr ustuni —
  **xato**: jim tashlab ketilsa UPDATE so'ralganidan ko'p qatorga tegardi.
- Filtr qiymati: `'...'` — matn (qo'shtirnoqsiz), butun son — son, qolgani (`007`, `1.5`) — matn.

Bir so'rovda bir necha jadval aralash — **object** yoki **array** ko'rinishida beriladi:

```json
{ "@operation": { ... } }
```
```json
{ "@operation": [ { ... }, { ... } ] }
```

#### 6.2. INSERT — Filtrsiz Yozish

```json
{
  "@operation": {
    "emp": {
      "full_name": "Aliyev Ali",
      "status":    1,
      "birthday":  "1990-05-15"
    }
  }
}
```

Natija:
```json
{
  "isOk": true,
  "data": {
    "update": [],
    "insert": [
      { "employee": { "full_name": "Aliyev Ali", "status": 1, "birthday": "1990-05-15" } }
    ]
  },
  "rejected": [],
  "message": "success"
}
```

> Whitelist'da `"employee:emp"` bo'lsa, `emp` → `employee` ga avtomatik o'giriladi va maydon mapping qo'llanadi.

#### 6.3. UPDATE — Filtri Bilan Yozish

```json
{
  "@operation": {
    "emp[id: 42]": {
      "full_name": "Karimov Bobur",
      "status":    0
    }
  }
}
```

Natija:
```json
{
  "isOk": true,
  "data": {
    "update": [
      {
        "filter":   { "id": 42 },
        "employee": { "full_name": "Karimov Bobur", "status": 0 }
      }
    ],
    "insert": []
  },
  "rejected": [],
  "message": "success"
}
```

#### 6.4. Bir Necha Jadval — Array Ko'rinishida

```json
{
  "@operation": [
    {
      "emp[id: 42]": { "status": 0 }
    },
    {
      "education": { "employee_id": 42, "end_year": 2020, "diploma_type_name": "Bakalavr" }
    }
  ]
}
```

Natija:
```json
{
  "isOk": true,
  "data": {
    "update": [
      { "filter": { "id": 42 }, "employee": { "status": 0 } }
    ],
    "insert": [
      { "employee_education": { "employee_id": 42, "end_year": 2020, "diploma_type_name": "Bakalavr" } }
    ]
  },
  "rejected": [],
  "message": "success"
}
```

#### 6.5. `rejected` — Whitelist'da Yo'q Maydonlar

Whitelist'da ko'rsatilmagan ustunlar xatolik chiqarmasdan `rejected` ro'yxatiga tushadi:

```json
{
  "@operation": {
    "emp[id: 5]": {
      "full_name": "Ali",
      "password":  "secret123"
    }
  }
}
```

Natija:
```json
{
  "isOk": true,
  "data": {
    "update": [{ "filter": { "id": 5 }, "employee": { "full_name": "Ali" } }],
    "insert": []
  },
  "rejected": ["password"],
  "message": "success"
}
```

> `rejected` bo'sh bo'lsa ham tekshirib oling — backend log yoki audit uchun ishlatishi mumkin.

#### 6.6. PHP Misoli

```php
$operationJson = json_encode([
    '@operation' => [
        ['emp[id: 42]'  => ['full_name' => 'Aliyev Ali', 'status' => 1]],
        ['education'    => ['employee_id' => 42, 'end_year' => 2021]],
    ]
]);

$raw    = $ffi->uaq_parse($operationJson, $whitelist, $relations, null);
$result = json_decode(\FFI::string($raw), true);
$ffi->uaq_free_string($raw);

if (!$result['isOk']) {
    throw new \RuntimeException($result['message']);
}

// rejected maydonlarni loglash
if (!empty($result['rejected'])) {
    logger()->warning('UAQ rejected fields: ' . implode(', ', $result['rejected']));
}

$pdo->beginTransaction();
try {
    foreach ($result['data']['update'] as $entry) {
        $filter = $entry['filter'];
        unset($entry['filter']);
        [$table, $fields] = [array_key_first($entry), reset($entry)];

        $setClauses    = implode(', ', array_map(fn($c) => "$c = :set_$c", array_keys($fields)));
        $whereClauses  = implode(' AND ', array_map(fn($c) => "$c = :where_$c", array_keys($filter)));
        $params        = array_merge(
            array_combine(array_map(fn($c) => "set_$c",   array_keys($fields)),  $fields),
            array_combine(array_map(fn($c) => "where_$c", array_keys($filter)),  $filter),
        );
        $pdo->prepare("UPDATE $table SET $setClauses WHERE $whereClauses")->execute($params);
    }

    foreach ($result['data']['insert'] as $entry) {
        [$table, $fields] = [array_key_first($entry), reset($entry)];
        $cols   = implode(', ', array_keys($fields));
        $places = implode(', ', array_map(fn($c) => ":$c", array_keys($fields)));
        $pdo->prepare("INSERT INTO $table ($cols) VALUES ($places)")->execute($fields);
    }

    $pdo->commit();
} catch (\Throwable $e) {
    $pdo->rollBack();
    throw $e;
}
```

---

### 7. Xavfsizlik Modeli

UAQ Engine ko'p qatlamli himoya tizimiga ega. Whitelist **majburiy**: berilmasa — `isOk: false` ("Whitelist is required"); bo'sh `{}` bo'lsa har qanday jadval `does not exist` bo'ladi. "Hammasi ochiq" rejim yo'q.

| Qatlam                 | Himoya                                                                                                      |
|------------------------|-------------------------------------------------------------------------------------------------------------|
| **Parameterization**   | Barcha filtr qiymatlari `:p1`, `:p2` — SQL injection imkonsiz                                               |
| **Whitelist**          | Frontend faqat ruxsat etilgan jadval/ustunlarga murojaat qiladi. Whitelist berilmasa — xato (hammasi ochiq emas) |
| **Ifoda allowlist'i**  | `@fields` ifodasi tokenlarga ajratiladi: har bir so'z — ruxsat etilgan funksiya (`CONCAT`, `TO_CHAR`, `COALESCE` …), kalit so'z (`CASE WHEN`, `IN`, `IS NULL` …), tip (`::text`) yoki joriy jadvalning whitelist ustuni. `SELECT`/`TABLE`/`VALUES`, sxemali chaqiruv, boshqa jadval ustuni (`o.col`), `;`, izoh, `E''`/`$$`, muvozanatsiz qavs — rad |
| **Raw SQL**            | `{"expression": ...}` faqat backend macro'larida; so'rovda kelsa — rad                                      |
| **$order validatsiya** | Format `ustun [ASC\|DESC]` + ustun whitelist'da bo'lishi shart                                               |
| **$join validatsiya**  | Faqat: `left`, `right`, `inner`, `full`, `cross` (va kalit ekvivalentlari)                                  |
| **Qat'iy `@source`**   | Noto'g'ri qoida (`$limit: ten`, `:`siz filtr, noma'lum `$join`, yaroqsiz `$order`/`$rel`) — xato; jim tashlab ketilsa so'ralganidan ko'p qator yoki noto'g'ri sahifa qaytardi |
| **$limit cheklovi**    | Maksimal `10 000`; `$limit`siz ro'yxat ham `LIMIT 10 000` oladi                                             |
| **$rel validatsiya**   | Faqat `^[a-zA-Z0-9_]+$` formatda                                                                            |
| **Alias majburiyati**  | Whitelist'da alias berilgan jadvalni haqiqiy nomi bilan chaqirish rad etiladi                               |
| **Qatorlar filtri**    | Kalitdagi `[...]` jadvalni o'qiydigan har bir SQL'da (`parents`, aggregat, BFS oraliq jadvali ham) — [2.4](#24-qatorlar-filtri--kalitdagi-) |
| **Mijoz `$join`**      | Faqat `left`/`inner`; `right`/`full`/`cross` faqat macro'da                                                  |
| **Matn literallari**   | Generator yozgan har bir literal `standard_conforming_strings` qiymatidan qat'i nazar bir xil o'qiladi (`\` bo'lsa — `E''`); mijoz ifodasidagi literalda `\` — rad |
| **Fayllar (base64)**   | Faqat root ichida (`..`/symlink bilan chiqib bo'lmaydi); bitta fayl ≤ 20 MiB, bir chaqiruvda jami ≤ 64 MiB |

#### Backend mas'uliyati — kutubxona buni QILMAYDI

1. **Ishonchli konfiguratsiya.** Whitelist mapping'lari, relation'lar, macro'lar va kalit filtrlari
   xom SQL sifatida qabul qilinadi — ular faqat dasturchi yozgan konfiguratsiyadan kelsin,
   hech qachon foydalanuvchi kiritgan ma'lumotdan yig'ilmasin.
2. **Har bir berilgan macro mijozga ochiq.** Mijoz uni nomi bilan chaqira oladi — ichki
   (faqat backend uchun) macro'ni shu chaqiruvga bermang.
3. **Foydalanuvchiga bog'liq ruxsat.** Whitelist "qaysi jadval/ustun/qator turi" ni cheklaydi,
   "bu foydalanuvchi qaysi qatorni ko'radi" ni emas — buni backend hal qiladi (2.4 ga qarang).
4. **Vaqt va hajm.** Chegaralar bor, lekin ichma-ich ro'yxatlar (har biri 10 000 gacha),
   `ILIKE '%...'` yoki katta `OFFSET` bazani band qila oladi: UAQ so'rovini `statement_timeout`
   bilan bajaring (masalan `SET LOCAL statement_timeout = '30s'` tranzaksiya ichida) va
   endpointga so'rovlar sonini cheklang.
5. **`@operation` natijasi.** Qiymatlarni faqat bind qiling; kim nimani o'zgartira olishini
   o'zingiz tekshiring.

---

## Frontend Qo'llanmasi

Frontend dasturchi **SQL bilmaydi** — faqat qaysi ma'lumot kerakligini JSON orqali bildiradi.

### 1. So'rov Strukturasi

Root kalit uchta variantdan biri:

| Kalit     | Qaytariladi                                 |
|-----------|---------------------------------------------|
| `@data`   | Bitta obyekt `{...}` (LIMIT 1)              |
| `@data[]` | Massiv `[{...}, ...]`                       |
| `@info`   | Jadval strukturasi va relation ro'yxati     |

```json
{
  "@data[]": {                          ← massiv qaytaradi
    "@source": "emp[status: 1]",        ← manba + filtrlar
    "@fields": { "id": "id" }           ← qaytariladigan maydonlar
  }
}
```

---

### 2. @source — Manba va Filtrlar

```
alias[maydon: qiymat, $limit: N, $offset: N, $order: col DIR, $join: tur, $rel: nom]
```

#### 2.1. Filtr Operatorlari

| Operator | SQL     | Misol                  |
|----------|---------|------------------------|
| `:`      | `=`     | `status: 1`            |
| `!:`     | `!=`    | `type: !: 0`           |
| `>`      | `>`     | `age: > 18`            |
| `<`      | `<`     | `age: < 65`            |
| `..`     | BETWEEN | `id: 1000..2000`       |
| `~`      | ILIKE (katta-kichik harf farqsiz) | `full_name: ~ Aliyev%` |
| `in`     | IN (max 1000 element) | `rank: in (1, 2, 3)`   |
| `null`   | IS NULL | `deleted_at: null`     |
| `!null`  | IS NOT NULL | `manager_id: !null` |
| `'...'`  | `=` (har doim matn) | `name: 'Ali, Vali'` |

```json
"@source": "emp[status: 1, id: 61480..66580, full_name: ~ Ali%, rank: in (1, 2, 3), $limit: 20]"
```

**`$or` — YOKI guruhi:** `emp[deleted_at: null, $or: [status: 1, full_name: ~ 'A%']]` →
`deleted_at IS NULL AND (status = :p1 OR full_name ILIKE :p2)`. Ichida yuqoridagi barcha
operatorlar ishlaydi; guruhdan tashqaridagi filtrlar bilan `AND` orqali birlashadi.

**Qiymat turi:** `=`, `!:`, `~` qiymati matn sifatida bog'lanadi (PostgreSQL ustun turiga o'zi
keltiradi); `>`, `<`, `..`, `in` da kanonik butun son (`5`, `-7`) — son, qolgani (`007`, `1.5`) — matn.

> **Foydalanuvchi matnini doim `'...'` ichida bering** (`'` → `''`): `full_name: 'Aliyev, Vali'`,
> `name: ~ 'O''Brien%'`, `code: in ('a,b', 'c')`. Qo'shtirnoq ichidagi vergul/qavs qoidani
> bo'lmaydi va ichidagi `..`, `null`, `>` operatorga aylanmaydi — qiymat har doim matn.
> Qo'shtirnoqsiz qiymatdagi vergul keyingi qoida deb o'qiladi (`, $limit: 1` qoida qo'shadi).

#### 2.2. Konfiguratsiya Parametrlari

| Parametr  | Misol             | Izoh                                             |
|-----------|-------------------|--------------------------------------------------|
| `$limit`  | `$limit: 20`      | Qaytariladigan maksimal qatorlar (max: 10 000)   |
| `$offset` | `$offset: 40`     | Skip — sahifalash uchun (max: 1 000 000)         |
| `$order`  | `$order: id DESC` | `ustun_nomi [ASC\|DESC]`; faqat **bitta** ustun (vergul qoidani ajratadi); ustun whitelist'da bo'lishi shart |
| `$join`   | `$join: inner`    | JOIN turini qo'lda o'zgartirish                  |
| `$rel`    | `$rel: emp_admin` | Bir necha relation bo'lganda aniq birini tanlash |
| `$or`     | `$or: [a: 1, b: 2]` | `(a = 1 OR b = 2)` — YOKI guruhi             |

**`$join` qiymatlari:**

| Qiymat              | JOIN turi  | Kim ishlata oladi |
|---------------------|------------|---|
| `left` yoki `->`    | LEFT JOIN  | mijoz, macro |
| `inner` yoki `-><-` | INNER JOIN | mijoz, macro |
| `right` yoki `<-`   | RIGHT JOIN | faqat macro |
| `full` yoki `<->`   | FULL JOIN  | faqat macro |
| `cross`             | CROSS JOIN | faqat macro |

Mijoz so'rovida `right`/`full`/`cross` — xato: ular child jadvalning root filtrlariga mos
kelmaydigan qatorlarini ham qaytaradi.

---

### 3. @fields — Maydonlar

#### 3.1. Massiv formatida (oddiy)

```json
"@fields": ["id", "full_name", "status"]
```

Barcha ruxsat etilgan maydonlar:
```json
"@fields": ["*"]
```

#### 3.2. Obyekt formatida (qayta nomlash va ifodalar)

```json
"@fields": {
  "employee_id":   "id",
  "ism_sharif":    "full_name",
  "tug_san":       "birthDay",
  "formatlangan":  "TO_CHAR(TO_TIMESTAMP(birthday), 'DD.MM.YYYY')",
  "yosh":          "EXTRACT(YEAR FROM AGE(TO_TIMESTAMP(birthday)))"
}
```

`"chiqish_kaliti": "manba_maydon_yoki_ifoda"` — chiqish JSON da `chiqish_kaliti` nomida, SQL da esa ifoda qiymatida ko'rinadi.

Ruxsat etilgan SQL funksiyalar: `CONCAT`, `SUBSTR`, `UPPER`, `LOWER`, `TRIM`, `LENGTH`, `COALESCE`, `NULLIF`, `TO_CHAR`, `TO_TIMESTAMP`, `TO_DATE`, `NOW`, `EXTRACT`, `AGE`, `CAST`, `ROUND`, `CEIL`, `FLOOR`, `ABS`, `SPLIT_PART`, `CASE WHEN ... END` va boshqalar.

---

### 4. Ichma-ich So'rovlar

#### 4.1. Bitta Ichki Obyekt (One-to-One)

```json
{
  "@data[]": {
    "@source": "emp[status: 1, $limit: 10]",
    "@fields": { "id": "id", "full_name": "full_name" },

    "department": {
      "@source": "departmentBasic[status: 1]",
      "@fields": { "id": "id", "name": "name" }
    }
  }
}
```

Natija:
```json
[{
  "id": 1, "full_name": "Aliyev Ali",
  "department": { "id": 5, "name": "Moliya bo'limi" }
}]
```

#### 4.2. Ichki Massiv (One-to-Many) — `[]` suffiks

```json
{
  "@data": {
    "@source": "emp[id: 42]",
    "@fields": { "id": "id", "full_name": "full_name" },

    "positions[]": {
      "@source": "departmentStaffPosition[status: 1, is_current: true, $limit: 5]",
      "@fields": { "id": "id", "begin_date": "start_time" }
    },

    "educations[]": {
      "@source": "education[$limit: 10, $order: id DESC]",
      "@fields": { "diploma_type": "diploma_type_name" }
    }
  }
}
```

#### 4.3. @flatten — Maydonlarni Ota Nodega Birlashtirish

```json
"degree": {
  "@source": "militaryDegree[current_degree: 1]",
  "@flatten": true,
  "@fields": { "degree_name": "name_uz", "degree_date": "given_date" }
}
```

`@flatten: true` bilan `degree` obyekti o'rniga uning maydonlari to'g'ridan-to'g'ri ota nodega qo'shiladi:

```
Flattensiz: { ..., "degree": { "degree_name": "Mayor", "degree_date": "2020-01-01" } }
Flattenli:  { ..., "degree_name": "Mayor", "degree_date": "2020-01-01" }
```

#### 4.4. `@mode: "values"` — Skalyar Massiv

Odatda `[]` bilan tugan list node **obyektlar massivini** qaytaradi: `[{"item_name": "control"}]`.  
`@mode: "values"` esa bitta maydon uchun **sof qiymatlar massivini** qaytaradi: `["control"]`.

**Shartlar:**
- Faqat bitta `@fields` maydoni bo'lishi kerak
- Child node bo'lmasligi kerak

```json
{
  "@data": {
    "@source": "adminUser[username: special-admin]",
    "@fields": { "id": "id", "username": "username" },

    "role[]": {
      "@source": "authAssignment",
      "@mode": "values",
      "@fields": ["item_name"]
    },
    "permissions[]": {
      "@source": "authItemChild",
      "@mode": "values",
      "@fields": ["child"]
    }
  }
}
```

Natija:
```json
{
  "id": -9999998,
  "username": "special-admin",
  "role":        ["control"],
  "permissions": ["organization/index", "employee-command-archive/ministry-..."]
}
```

| `@mode`    | `@fields`                    | Natija                              |
|------------|------------------------------|-------------------------------------|
| (yo'q)     | `["item_name"]`              | `[{"item_name": "control"}]`        |
| `"values"` | `["item_name"]`              | `["control"]`                       |
| `"values"` | `{"name": "item_name"}`      | `["control"]` (kalit e'tiborga olinmaydi) |
| `"values"` | 2+ maydon yoki child bor     | Fallback: `[{"key": val, ...}]`     |

---

### 5. Maxsus Maydon Funksiyalari

Bu funksiyalar `@fields` ichida ishlatiladi va Engine tomonidan maxsus SQL ga aylantiriladi.

---

#### 5.1. `parents()` — Ierarxik Yo'l (Breadcrumb)

Joriy nodening o'zi va barcha ajdodlarini root dan boshlab tartibli qaytaradi.

```
parents(parent_ustun, id_ustun, maydonlar [, max_daraja])
```

**Maydon formatlari + ixtiyoriy chuqurlik parametri:**

```json
"@fields": {
  "dep_path":  "parents(parent_id, id, [name])",
  "dep_path5": "parents(parent_id, id, [name], 5)",
  "dep_multi": "parents(parent_id, id, [name, code])",
  "dep_obj":   "parents(parent_id, id, {nn: name})",
  "dep_str":   "parents(parent_id, id, name)"
}
```

| Sintaksis            | Natija formati                                        |
|----------------------|-------------------------------------------------------|
| `[col]`              | `[{"col": "..."}, ...]` — JSON massiv                 |
| `[col1, col2]`       | `[{"col1": "...", "col2": "..."}, ...]`               |
| `{key: col}`         | `[{"key": "..."}, ...]` — custom kalit nomi           |
| `{k1: c1, k2: c2}`  | `[{"k1": "...", "k2": "..."}, ...]`                   |
| `col`                | `"root, ..., joriy"` — vergul bilan ajratilgan string |
| **4-arg:** `, N`     | Maksimal N daraja (standart = **50**)                 |

**Natija tartibi:** root birinchi → joriy node oxirida (breadcrumb).

> ⚠️ **`max_daraja` parametri (4-argument):**
> - Standart: **50** — aksariyat ierarxiyalar uchun yetarli
> - DB da `parent_id` zanjiri buzilgan (tsikl) bo'lsa ham faqat N darajagacha boradi
> - Haqiqiy ierarxiya chuqurligidan 1-2 ta ortiq qo'ying: `parents(parent_id, id, [name], 8)`
> - Ichki `_seen` array ham ishlaydi: bir xil ID ikki marta uchrasada darhol to'xtaydi

**Misol:**
```json
{
  "@data[]": {
    "@source": "emp[status: 1, $limit: 10]",
    "@fields": { "id": "id", "full_name": "full_name" },

    "department": {
      "@source": "departmentBasic",
      "@fields": {
        "id":       "id",
        "name":     "name",
        "dep_path": "parents(parent_id, id, [name])",
        "dep_str":  "parents(parent_id, id, name)"
      }
    }
  }
}
```

Natija:
```json
{
  "department": {
    "id": 13743,
    "name": "Ikkinchi guruh",
    "dep_path": [
      { "name": "Respublika boshqarmasi" },
      { "name": "Hududiy boshqarma" },
      { "name": "Tuman bo'limi" },
      { "name": "Tarkibiy bo'linma" }
    ],
    "dep_str": "Respublika boshqarmasi, Hududiy boshqarma, Tuman bo'limi, Tarkibiy bo'linma"
  }
}
```

> ⚠️ `parents()` uchun `parent_ustun` va `id_ustun` whitelist'da bo'lishi shart.
> Tsiklli ma'lumotlarda 50 daraja chegarasi avtomatik qo'llanadi.
> Jadvalning qatorlar filtri ([2.4](#24-qatorlar-filtri--kalitdagi-)) ajdodlarga ham qo'llanadi:
> filtrga mos kelmaydigan ajdod va undan yuqorisi zanjirga kirmaydi.

---

#### 5.2. Lokal Aggregat Funksiyalar

Agar bir node'ning **barcha** `@fields` qiymatlari aggregate funksiya bo'lsa va `@source` filtrlarida filtrsiz bo'lsa, Engine JOIN qilmay, har biri mustaqil correlated subquery sifatida generatsiya qiladi — natijalar to'g'ri va samarali.

```json
"education_data": {
  "@source": "education",
  "@fields": {
    "jami":          "count(*)",
    "oxirgi_yil":    "max(end_year)",
    "eng_erta":      "min(end_year)",
    "faollar":       "count([status: 1])",
    "faol_id_yig":   "sum([status: 1].id)",
    "o_rtacha_yil":  "avg([status: 1].end_year)"
  }
}
```

**Funksiyalar va sintaksis:**

| Funksiya          | Sintaksis                | Ma'nosi                         |
|-------------------|--------------------------|---------------------------------|
| `count(*)`        | `count(*)`               | Barcha qatorlar soni            |
| `count([f: v])`   | `count([status: 1])`     | Filtrlangan qatorlar soni       |
| `max(col)`        | `max(end_year)`          | Maksimal qiymat                 |
| `min(col)`        | `min(end_year)`          | Minimal qiymat                  |
| `sum([f: v].col)` | `sum([status: 1].id)`    | Filtrlangan qatorlar yig'indisi |
| `avg([f: v].col)` | `avg([status: 1].score)` | Filtrlangan qatorlar o'rtachasi |

**Filter sintaksisi `[field: value]`** — `@source` filtri bilan bir xil operatorlar:

```json
"count([status: 1])"             ← status = 1
"count([year: > 2020])"          ← year > 2020
"sum([type: in (1, 2)].score)"   ← type IN (1, 2) bo'lganda score yig'indisi
"max([active: !: 0].salary)"     ← active != 0 bo'lganda maksimal salary
```

> ⚠️ Lokal aggregat faqat **bitta darajada** ishlaydi: ota jadval bilan to'g'ridan-to'g'ri relation (yoki
> bitta qadamli yo'l) bo'lishi kerak. Node'ning `@source` filtrlari, `$or` guruhlari va jadvalning
> qatorlar filtri **har bir** aggregat subquery'siga qo'shiladi; node faqat aggregatlardan iborat bo'lsa
> JOIN qilinmaydi (ota qatorlar ko'paymaydi), shuning uchun bunday node'da `$join` hech narsani o'zgartirmaydi.
> Aggregat filtri ichida ham `$or` ishlaydi: `count([$or: [year: 2001, year: 2002]])`.

---


### 6. Amaliy Misollar

#### Misol 1: Ro'yxat + Sahifalash

```json
{
  "@data[]": {
    "@source": "emp[status: 1, $limit: 20, $offset: 0, $order: id DESC]",
    "@fields": ["id", "full_name", "jshshir", "birthDay"]
  }
}
```

#### Misol 2: Bitta Xodim — To'liq Ma'lumot

```json
{
  "@data": {
    "@source": "emp[status: 1, id: 42]",
    "@fields": {
      "id":        "id",
      "full_name": "full_name",
      "birthDay":  "birthDay",
      "jshshir":   "jshshir"
    },

    "boshqarma": {
      "@source": "org[status: 1]",
      "@flatten": true,
      "@fields":  { "viloyat_name": "title" }
    },

    "lavozim": {
      "@source": "departmentStaffPosition[status: 1, is_current: true]",
      "@flatten": true,
      "@fields":  { "begin_date": "start_time" },

      "bo_lim": {
        "@source": "departmentBasic[status: 1]",
        "@flatten": true,
        "@fields":  { "bo_lim_nomi": "name", "dep_path": "parents(parent_id, id, [name])" }
      }
    },

    "ta_limlar[]": {
      "@source": "education[$limit: 5, $order: id DESC]",
      "@fields":  { "diploma_turi": "diploma_type_name", "yil": "end_year" }
    },

    "statistika": {
      "@source": "education",
      "@fields":  {
        "jami_ta_lim":  "count(*)",
        "so_nggi_yil":  "max(end_year)",
        "faol_soni":    "count([status: 1])"
      }
    }
  }
}
```

#### Misol 3: Ierarxik Bo'limlar

```json
{
  "@data[]": {
    "@source": "emp[status: 1, id: 61480..66580, $limit: 10]",
    "@fields": { "id": "id", "full_name": "full_name" },

    "department": {
      "@source": "departmentBasic",
      "@fields": {
        "id":       "id",
        "name":     "name",
        "dep_path": "parents(parent_id, id, [name])",
        "dep_obj":  "parents(parent_id, id, {title: name})",
        "dep_str":  "parents(parent_id, id, name)"
      }
    }
  }
}
```

#### Misol 4: Virtual Maydon Bilan Filtr

```json
{
  "@data[]": {
    "@source": "departmentBasic[status: 1, has_children: true, $limit: 20]",
    "@fields": {
      "id":           "id",
      "name":         "name",
      "has_children": "has_children"
    }
  }
}
```

#### Misol 5: @info — Tizim Strukturasi

```json
{ "@info": ["@tables[*]", "@relations"] }
```

---

## Chiqish Formati

### Muvaffaqiyatli natija

```json
{
  "isOk":        true,
  "sql":         "SELECT COALESCE(json_agg(t.uaq_data), '[]'::json) FROM (...) t",
  "total":       "SELECT COUNT(*) FROM employee AS emp WHERE emp.status = :p1",
  "totalParams": { "p1": 1 },
  "params":      { "p1": 1, "p2": "Aliyev%" },
  "message":     "success"
}
```

- `sql` bitta qator, bitta ustun qaytaradi — tayyor JSON (`@data[]` → massiv, `@data` → obyekt yoki `null`).
- `total` / `totalParams` — **faqat `@data[]`** da: shu filtrlar bilan, LIMIT/OFFSET'siz jami son
  (sahifalash uchun). `totalParams` — faqat `total` da ishlatilgan parametrlar; `params` ni
  `total` ga bermang (PDO `HY093`).
- Parametrlar nomlangan (`:p1`, `:p2` …). PDO va Spring `NamedParameterJdbcTemplate` ularni
  to'g'ridan-to'g'ri qabul qiladi; boshqa drayverlar uchun → [Barcha Integratsiya Tillari](#barcha-integratsiya-tillari).

### Xatolik natijasi

```json
{
  "isOk":    false,
  "sql":     null,
  "params":  null,
  "message": "Generation Error: Column 'password' does not exist in table 'emp'"
}
```

### @info natijasi

```json
{
  "isOk":      true,
  "sql":       "WITH input_json AS (...) SELECT jsonb_build_object(...)",
  "params":    null,
  "message":   "info"
}
```

SQL ni bazaga yuborib natija olasiz:
```json
{
  "tables": {
    "emp":             { "id": "integer", "full_name": "character varying", "birthDay": "character varying" },
    "departmentBasic": { "id": "integer", "name": "character varying",     "has_children": "boolean" }
  },
  "relations": ["emp->dept", "dept->deptBasic", "deptBasic->org"]
}
```

---

## Cheklovlar va Xatolar

### Mijoz ifodasida nima ruxsat etiladi (allowlist)

`@fields` ifodasi va hisoblangan filtr maydoni so'zma-so'z tekshiriladi; ro'yxatda **yo'q** har
qanday so'z rad etiladi (qora ro'yxat emas — bo'sh joy/qator hiylalari bilan aylanib bo'lmaydi):

| Tur | Ruxsat etilgan |
|---|---|
| Funksiyalar | `CONCAT` `CONCAT_WS` `SUBSTR` `SUBSTRING` `LEFT` `RIGHT` `REPLACE` `UPPER` `LOWER` `TRIM` `LTRIM` `RTRIM` `LENGTH` `CHAR_LENGTH` `POSITION` `COUNT` `SUM` `AVG` `MAX` `MIN` `COALESCE` `NULLIF` `GREATEST` `LEAST` `DATE_FORMAT` `TO_CHAR` `TO_TIMESTAMP` `TO_DATE` `NOW` `DATE_TRUNC` `EXTRACT` `AGE` `CAST` `ROUND` `CEIL` `FLOOR` `ABS` `POWER` `SQRT` `MOD` `SIGN` `SPLIT_PART` `JSON_EXTRACT_PATH_TEXT` `JSONB_EXTRACT_PATH_TEXT` `JSON_BUILD_OBJECT` |
| Kalit so'zlar | `CASE WHEN THEN ELSE END` `AS` `IN` `IS` `NULL` `AND` `OR` `NOT` `TRUE` `FALSE` `BETWEEN` `LIKE` `ILIKE` `DISTINCT` `FROM` `FOR` `INTERVAL` `CURRENT_DATE` `CURRENT_TIMESTAMP` `CURRENT_TIME` `LEADING` `TRAILING` `BOTH` |
| `EXTRACT(… FROM)` qismi | `YEAR` `MONTH` `DAY` `HOUR` `MINUTE` `SECOND` `EPOCH` `DOW` `DOY` `WEEK` `QUARTER` |
| Tiplar (`::tip`, `CAST(x AS tip)`) | `text` `varchar` `char` `int` `int2/4/8` `integer` `bigint` `smallint` `numeric` `decimal` `real` `float4/8` `boolean` `bool` `date` `time` `timestamp` `timestamptz` `interval` `json` `jsonb` `uuid` |
| Ustunlar | Faqat **joriy** jadvalning whitelist ustunlari (boshqa jadval `alias.col` — rad) |
| Literal | `'matn'` (`''` — qo'shtirnoq), sonlar |

Har doim rad: `SELECT`/`TABLE`/`VALUES`/`WITH`, `ORDER BY`/`GROUP BY`/`UNION` va h.k., sxemali
chaqiruv (`pg_catalog.x()`), `;`, `--`, `/* */`, `E'...'`, `$$...$$`, muvozanatsiz qavs.
Bu so'zlar faqat backend **macro** va whitelist mapping'larida (ishonchli SQL) ishlaydi.

### Umumiy xatolar va yechimlari

| Xato xabari                                     | Sabab                                         | Yechim                                          |
|-------------------------------------------------|-----------------------------------------------|-------------------------------------------------|
| `Table 'X' does not exist`                      | Whitelist'da jadval yo'q yoki noto'g'ri alias | Whitelist'ga qo'shing yoki alias tekshiring     |
| `Column 'X' does not exist in table 'Y'`        | Ustun whitelist'da yo'q                       | Whitelist'ga ustunni qo'shing                   |
| `No connection for A->B`                        | Jadvallar orasida relation yo'q               | Relations'ga qo'shing yoki auto-path tekshiring |
| `Function 'X' is not allowed`                   | Ruxsat etilmagan SQL funksiyasi               | Faqat ruxsat etilgan funksiyalardan foydalaning |
| `'X' is not allowed here`                       | @fields da `SELECT`/`ORDER` kabi so'z          | Native SQL funksiyalar bilan almashtiring       |
| `Invalid rule 'X': expected 'field: value'`     | `@source` qoidasida `:` yo'q                   | `maydon: qiymat` ko'rinishida yozing            |
| `Macros Parse Error`                            | Backend bergan macros JSON buzuq               | Macro konfiguratsiyasini tuzating               |
| `parents() string format supports only 1 field` | String formatda bir necha ustun               | `[col1, col2]` yoki `{k:col}` ishlatilsin       |
| `Whitelist is required`                         | Whitelist berilmagan                          | Whitelist bering — "hammasi ochiq" rejim yo'q   |
| `$limit must be a non-negative integer ...`     | `$limit`/`$offset` son emas yoki manfiy       | Butun son yozing                                |
| `Unknown $join type ...` / `Invalid $rel ...`   | Noma'lum JOIN turi yoki yaroqsiz relation nomi | Jadvaldagi qiymatlardan foydalaning            |
| `@tables requires a value ...`                  | `@info` da yalang `@tables`                    | `@tables[*]` yoki `@tables[a, b~]`              |
| `@operation filter 'X' must be 'field: value' ...` | `@operation` filtrida `=` dan boshqa operator | Faqat `maydon: qiymat` yozing                 |
| `$join: X is not allowed in a client query ...` | Mijoz `right`/`full`/`cross` so'ragan          | `left` yoki `inner`; boshqasi faqat macro'da    |
| `Backslash is not allowed in string literals`   | Ifodadagi `'...'` ichida `\`                   | Qiymatni filtr (parametr) orqali bering         |
| `$or is not allowed in @operation ...`          | `@operation` kalitida `$or`                    | Har bir qatorni alohida yozing                  |

### Chegaralar

| Parametr               | Chegara    | Izoh                                            |
|------------------------|------------|-------------------------------------------------|
| `$limit`               | max 10 000 | Kattaroq qiymat 10 000 ga tushiriladi; berilmasa ro'yxat uchun 10 000 |
| `$offset`              | max 1 000 000 | Oshsa — xato (jim kesilmaydi)                 |
| `IN (...)`             | 1 000 element | Oshsa — xato                                  |
| So'rov hajmi / tugunlar | 1 MiB / 256 | Oshsa — xato                                  |
| Base64 fayl            | 20 MiB     | Kattaroq fayl yo'l (path) holida qoladi         |
| Base64 jami (1 chaqiruv) | 64 MiB   | Byudjet tugagach qolgan yo'llar o'zgarmaydi     |
| `parents()` chuqurligi | 50         | Tsiklli ma'lumotlarga qarshi himoya             |

---

## Fayl Ma'lumotlarini Base64 ga Aylantirish

Bazadan kelgan JSON ichidagi fayl yo'llarini (masalan `/uploads/photo.jpg`) to'g'ridan-to'g'ri Base64 data URI ga o'giradi. Bitta API so'rovda ham ma'lumot, ham fayl tarkibini qaytarish uchun ishlatiladi.

### API

```c
char* uaq_inject_base64_files(
    const char* json_result,     // Bazadan kelgan JSON string
    const char* root_files_path, // Fayllar joylashgan asosiy papka, masalan "/var/www/project"
    const char* trigger_prefix   // Qaysi qiymatlarni o'girish kerak, masalan "/uploads/"
);
```

- `json_result` — PostgreSQL dan kelgan JSON string (ichida fayl yo'llari bor)
- `root_files_path` — serverda fayllar joylashgan papka (`/var/www/project`)
- `trigger_prefix` — shu prefiksdagi qiymatlarni base64 ga o'giradi (`/uploads/`)

### PHP misoli

```php
// 1. UAQ orqali SQL va params oling
$raw    = $ffi->uaq_parse($jsonInput, $whitelist, $relations, null);
$result = json_decode(\FFI::string($raw), true);
$ffi->uaq_free_string($raw);

// 2. Bazaga yuboring
$stmt = $pdo->prepare($result['sql']);
$stmt->execute($result['params']);
$dbJson = $stmt->fetchColumn();   // PostgreSQL json_agg natijasi

// 3. Fayl yo'llarini base64 ga o'girish
$raw2   = $ffi->uaq_inject_base64_files($dbJson, '/var/www/project', '/uploads/');
$final  = json_decode(\FFI::string($raw2), true);
$ffi->uaq_free_string($raw2);
```

### Natija

```
Avval:  { "photo": "/uploads/pasport.jpg" }
Keyin:  { "photo": "data:image/jpeg;base64,/9j/4AAQSkZJRgAB..." }
```

Qo'llab-quvvatlanadigan MIME turlar:

| Kengaytma     | MIME                       |
|---------------|----------------------------|
| `jpg`, `jpeg` | `image/jpeg`               |
| `png`         | `image/png`                |
| `gif`         | `image/gif`                |
| `webp`        | `image/webp`               |
| `svg`         | `image/svg+xml`            |
| `pdf`         | `application/pdf`          |
| `mp4`         | `video/mp4`                |
| Boshqa        | `application/octet-stream` |

> ⚠️ **Qachon ishlatish kerak:** Bitta rekord batafsil ko'rinishida (bitta xodim kartasi, bitta hujjat).
> **Qachon ishlatmaslik kerak:** Ro'yxat endpointlarida — Base64 hajmni ~33% kattalashtiradi.

---

## Barcha Integratsiya Tillari

### PHP (FFI)

```php
<?php
class UAQEngine
{
    private \FFI $ffi;

    public function __construct(string $soPath)
    {
        $this->ffi = \FFI::cdef("
            char* uaq_parse(const char* json, const char* wl, const char* rels, const char* macros);
            char* uaq_inject_base64_files(const char* json, const char* path, const char* prefix);
            void  uaq_free_string(char* s);
        ", $soPath);
    }

    public function parse(string $json, string $whitelist, string $relations, ?string $macros = null): array
    {
        $raw    = $this->ffi->uaq_parse($json, $whitelist, $relations, $macros);
        $result = json_decode(\FFI::string($raw), true);
        $this->ffi->uaq_free_string($raw);
        return $result;
    }

    public function injectFiles(string $jsonResult, string $rootPath, string $prefix): mixed
    {
        $raw    = $this->ffi->uaq_inject_base64_files($jsonResult, $rootPath, $prefix);
        $result = json_decode(\FFI::string($raw), true);
        $this->ffi->uaq_free_string($raw);
        return $result;
    }
}

// Ishlatish
$uaq    = new UAQEngine(__DIR__ . '/libjson_to_sql.so');
$result = $uaq->parse($jsonInput, $whitelist, $relations);

if (!$result['isOk']) {
    http_response_code(400);
    echo json_encode(['error' => $result['message']]);
    exit;
}

$stmt = $pdo->prepare($result['sql']);
$stmt->execute($result['params']);
$data = $stmt->fetchColumn();    // JSON string (PostgreSQL json_agg)
echo $data;
```

---

### Python (ctypes)

```python
import ctypes
import json
from typing import Optional

class UAQEngine:
    def __init__(self, so_path: str):
        self.lib = ctypes.CDLL(so_path)
        # restype c_void_p: c_char_p nusxa qaytaradi va free noto'g'ri xotirani bo'shatadi
        self.lib.uaq_parse.restype                = ctypes.c_void_p
        self.lib.uaq_parse.argtypes               = [ctypes.c_char_p] * 4
        self.lib.uaq_inject_base64_files.restype  = ctypes.c_void_p
        self.lib.uaq_inject_base64_files.argtypes = [ctypes.c_char_p] * 3
        self.lib.uaq_free_string.argtypes         = [ctypes.c_void_p]

    def _take(self, ptr) -> dict:
        try:
            return json.loads(ctypes.string_at(ptr).decode())
        finally:
            self.lib.uaq_free_string(ptr)

    def parse(self, json_input: str, whitelist: str, relations: str,
              macros: Optional[str] = None) -> dict:
        raw = self.lib.uaq_parse(
            json_input.encode(),
            whitelist.encode(),
            relations.encode(),
            macros.encode() if macros else None
        )
        return self._take(raw)

    def inject_files(self, json_result: str, root_path: str, prefix: str) -> dict:
        raw = self.lib.uaq_inject_base64_files(
            json_result.encode(),
            root_path.encode(),
            prefix.encode()
        )
        return self._take(raw)

# Ishlatish
uaq    = UAQEngine('./libjson_to_sql.so')
result = uaq.parse(json_input, whitelist, relations)

if not result['isOk']:
    raise ValueError(result['message'])

# psycopg2 `:p1` ni tanimaydi → `%(p1)s`; SQL ichidagi `%` → `%%`
import re
sql = re.sub(r'(?<!:):(p\d+)\b', r'%(\1)s', result['sql'].replace('%', '%%'))
cur.execute(sql, result['params'])
data = cur.fetchone()[0]    # JSON string
```

---

### Node.js (ffi-napi)

```js
const ffi  = require('ffi-napi');
const ref  = require('ref-napi');

const lib = ffi.Library('./libjson_to_sql.so', {
    // 'pointer' — 'string' nusxa qaytaradi va asl xotirani bo'shatib bo'lmaydi
    uaq_parse:               ['pointer', ['string', 'string', 'string', 'string']],
    uaq_inject_base64_files: ['pointer', ['string', 'string', 'string']],
    uaq_free_string:         ['void',    ['pointer']],
});

function take(ptr) {
    try { return JSON.parse(ref.readCString(ptr, 0)); }
    finally { lib.uaq_free_string(ptr); }
}

class UAQEngine {
    parse(jsonInput, whitelist, relations, macros = null) {
        return take(lib.uaq_parse(jsonInput, whitelist, relations, macros));
    }
    injectFiles(jsonResult, rootPath, prefix) {
        return take(lib.uaq_inject_base64_files(jsonResult, rootPath, prefix));
    }
}

// node-postgres pozitsion ($1, $2 …) parametr kutadi: :pN → $N
function toPositional(sql, params) {
    const values = [];
    const text = sql.replace(/(?<!:):p(\d+)\b/g, (_, n) => { values[n - 1] = params[`p${n}`]; return `$${n}`; });
    return { text, values };
}

// Ishlatish (Express.js)
const uaq = new UAQEngine();

app.post('/api/query', async (req, res) => {
    const result = uaq.parse(
        JSON.stringify(req.body),
        WHITELIST,
        RELATIONS
    );

    if (!result.isOk) {
        return res.status(400).json({ error: result.message });
    }

    const { rows } = await pool.query(toPositional(result.sql, result.params));
    res.json(rows[0]);
});
```

---

### Java (JNI + JNA)

```java
// pom.xml: net.java.dev.jna:jna:5.13.0

import com.sun.jna.Library;
import com.sun.jna.Native;
import com.sun.jna.Pointer;

public class UAQEngine {

    interface UAQLib extends Library {
        UAQLib INSTANCE = Native.load("json_to_sql", UAQLib.class);
        Pointer uaq_parse(String json, String whitelist, String relations, String macros);
        Pointer uaq_inject_base64_files(String jsonResult, String rootPath, String prefix);
        void    uaq_free_string(Pointer s);
    }

    public Map<String, Object> parse(String json, String whitelist,
                                     String relations, String macros) {
        Pointer raw = UAQLib.INSTANCE.uaq_parse(json, whitelist, relations, macros);
        try {
            String resultStr = raw.getString(0);
            return new ObjectMapper().readValue(resultStr, Map.class);
        } finally {
            UAQLib.INSTANCE.uaq_free_string(raw);
        }
    }
}

// Ishlatish
UAQEngine uaq    = new UAQEngine();
Map result       = uaq.parse(jsonInput, whitelist, relations, null);

if (!(Boolean) result.get("isOk")) {
    throw new RuntimeException((String) result.get("message"));
}

String sql           = (String) result.get("sql");
Map<String, Object> params = (Map) result.get("params");

// Spring JDBC bilan
List<Map<String, Object>> data = namedJdbc.queryForList(sql, params);
```

---

### Go (cgo)

```go
package uaq

/*
#cgo LDFLAGS: -L. -ljson_to_sql
#include <stdlib.h>

char* uaq_parse(const char* json, const char* wl, const char* rels, const char* macros);
char* uaq_inject_base64_files(const char* json, const char* path, const char* prefix);
void  uaq_free_string(char* s);
*/
import "C"
import (
    "encoding/json"
    "unsafe"
)

type ParseResult struct {
    IsOk    bool                   `json:"isOk"`
    SQL     string                 `json:"sql"`
    Params  map[string]interface{} `json:"params"`
    Message string                 `json:"message"`
}

func Parse(jsonInput, whitelist, relations string, macros *string) (*ParseResult, error) {
    cJson      := C.CString(jsonInput)
    cWl        := C.CString(whitelist)
    cRels      := C.CString(relations)
    defer C.free(unsafe.Pointer(cJson))
    defer C.free(unsafe.Pointer(cWl))
    defer C.free(unsafe.Pointer(cRels))

    var cMacros *C.char
    if macros != nil {
        cMacros = C.CString(*macros)
        defer C.free(unsafe.Pointer(cMacros))
    }

    raw := C.uaq_parse(cJson, cWl, cRels, cMacros)
    defer C.uaq_free_string(raw)

    var result ParseResult
    if err := json.Unmarshal([]byte(C.GoString(raw)), &result); err != nil {
        return nil, err
    }
    return &result, nil
}
```

---

## Build va O'rnatish

### Kutubxonani Kompilyatsiya Qilish

```bash
# Reliz versiyasi (.so faylini olish)
cargo build --release

# Natija:
# target/release/libjson_to_sql.so   (Linux)
# target/release/libjson_to_sql.dylib (macOS)
# target/release/json_to_sql.dll      (Windows'da build qilinganda)

# Linux'dan Windows uchun (mingw-w64 o'rnatilgan bo'lsin)
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
# → target/x86_64-pc-windows-gnu/release/json_to_sql.dll
```

> C ABI (`uaq_parse`, `uaq_inject_base64_files`, `uaq_free_string`) barqaror — kutubxonani
> almashtirish uchun chaqiruvchi kodni o'zgartirish shart emas. Lekin `.so` jarayonga bir marta
> yuklanadi: almashtirilgandan keyin PHP-FPM/worker'larni **qayta yuklang** (`systemctl reload php*-fpm`),
> aks holda eski versiya ishlashda davom etadi.

### Rust'dan chaqirish

FFI funksiyalari `unsafe extern "C"` (xom ko'rsatkich qabul qiladi), shuning uchun Rust'dan
chaqiruv `unsafe { ... }` ichida bo'ladi va natija `uaq_free_string` bilan bo'shatiladi:

```rust
use std::ffi::{CStr, CString};
use json_to_sql::api::{uaq_parse, uaq_free_string};

let (q, wl) = (CString::new(query)?, CString::new(whitelist)?);
let json = unsafe {
    let p = uaq_parse(q.as_ptr(), wl.as_ptr(), std::ptr::null(), std::ptr::null());
    let s = CStr::from_ptr(p).to_string_lossy().into_owned();
    uaq_free_string(p);
    s
};
```

### .so Faylini Joylashtirish (Linux)

```bash
# Loyiha papkasiga nusxalash
cp target/release/libjson_to_sql.so /var/www/your-project/

# Yoki tizim kutubxona papkasiga
sudo cp target/release/libjson_to_sql.so /usr/local/lib/
sudo ldconfig
```

### PHP uchun php.ini Sozlamasi

```ini
; php.ini
extension=ffi
ffi.enable=true
```

### Testlarni Ishlatish

```bash
# Barcha testlar
cargo test

# Bitta test
cargo test test_parents_cte_generation -- --nocapture

# Reliz rejimida test
cargo test --release

# Generatsiya qilingan SQL'ni haqiqiy PostgreSQL'da EXPLAIN bilan tekshirish (ixtiyoriy)
UAQ_TEST_PG_URL=postgres://user:pass@127.0.0.1:5432/db cargo test --test postgres_tests

# Fuzz: ko'proq tasodifiy kirish (standart 3000)
UAQ_FUZZ_ITERS=200000 cargo test --release --test fuzz_tests
```

---

## Best Practices

### Backend Uchun

**✅ To'g'ri: Whitelist'ni konfiguratsiya faylida saqlang**
```php
// config/whitelist.php
return json_encode([
    'employee:emp' => ['id', 'full_name', 'status', 'birthday'],
    'education:edu' => ['id', 'status', 'end_year', 'diploma_type_name'],
]);
```

**✅ To'g'ri: Relations'ni bir martalik konfiguratsiyada belgilang**
```php
// config/relations.php
return json_encode([
    'emp->edu'           => '@join @table ON @2.employee_id = @1.id',
    'emp->dept'          => '@join @table ON @2.employee_id = @1.id',
    'dept->deptBasic'    => '@join @table ON @2.id = @1.department_basic_id',
    'deptBasic<->org'    => '@join @table ON @1.organization_id = @2.id',
]);
```

**✅ To'g'ri: `uaq_free_string()` ni har doim chaqiring**
```php
$raw = $ffi->uaq_parse(...);
try {
    $result = json_decode(\FFI::string($raw), true);
} finally {
    $ffi->uaq_free_string($raw);   // try/finally — xato bo'lsa ham tozalanadi
}
```

**✅ To'g'ri: `isOk` ni tekshirib so'ng SQL'ni ishlatilg**
```php
if (!$result['isOk']) {
    // $result['message'] — xato sababi
    // Log yozib foydalanuvchiga umumiy xato qaytaring
    logger()->error('UAQ Error: ' . $result['message']);
    return response()->json(['error' => 'So\'rov noto\'g\'ri'], 400);
}
$stmt = $pdo->prepare($result['sql']);
$stmt->execute($result['params']);
```

**❌ Noto'g'ri: SQL ni string birlashtirish bilan ishlatish**
```php
// HECH QACHON BUNDAY QILMANG!
$db->query($result['sql']);                          // params yo'q — injection xavfi
$db->query($result['sql'] . " LIMIT " . $limit);    // qo'shimcha birlashtirish
```

**❌ Noto'g'ri: Foydalanuvchi matnini qo'shtirnoqsiz `@source` ga qo'shish**
```php
// "Ali, $limit: 1" kiritilsa — qo'shimcha qoida bo'lib qoladi
$source = "emp[full_name: ~ {$search}%]";
// To'g'ri: '...' ichida, ' → ''
$source = "emp[full_name: ~ '" . str_replace("'", "''", $search) . "%']";
```

---

### Frontend Uchun

**✅ To'g'ri: `@info` dan foydalanib mavjud maydonlarni bilib oling**
```json
{ "@info": ["@tables[*]"] }
```
Keyin qaytgan `tables` dan qaysi alias va maydonlar borligini bilasiz.

**✅ To'g'ri: Filtrlarni to'g'ri formatda yozing**
```json
"@source": "emp[status: 1, id: in (1, 2, 3), name: ~ Ali%, age: > 18]"
```

**✅ To'g'ri: Lokal aggregatlardan foydalaning (JOIN oldini olish)**
```json
"stats": {
  "@source": "education",
  "@fields": {
    "total":  "count(*)",
    "active": "count([status: 1])",
    "last":   "max(end_year)"
  }
}
```

**✅ To'g'ri: `parents()` bilan ierarxik ma'lumot oling**
```json
"department": {
  "@source": "departmentBasic",
  "@fields": {
    "id":       "id",
    "name":     "name",
    "breadcrumb": "parents(parent_id, id, [name])",
    "path_str":   "parents(parent_id, id, name)"
  }
}
```

**❌ Noto'g'ri: Bir martada haddan ko'p `parents()` chaqiruvi**
```json
// Har bir parents() — alohida WITH RECURSIVE = bazaga alohida so'rov
// Kerak bo'lgan formatni tanlang, ikkalasini birga oling agar kerak bo'lsa
"dep_path":  "parents(parent_id, id, [name])",        // JSON array uchun
"dep_str":   "parents(parent_id, id, name)",           // String uchun — ikkala format kerak bo'lsa OK
"dep_extra": "parents(parent_id, id, [name, code])",   // Bu ortiqcha agar faqat name kerak bo'lsa
```

**❌ Noto'g'ri: Haddan ko'p ichma-ich massiv (LATERAL per-row)**
```json
// Har bir [] LATERAL subquery — katta to'plamda sekin
"@data[]": {
  "@source": "emp[$limit: 1000]",
  "positions[]":  { ... },     // 1000 lateral
  "educations[]": { ... },     // 1000 lateral
  "documents[]":  { ... }      // 1000 lateral — juda sekin!
}
```
Katta ro'yxatlar uchun avval asosiy ma'lumotni, keyin alohida so'rovda tafsilotni oling.

**✅ To'g'ri: Katta ro'yxatlar uchun $limit va $offset ishlating**
```json
"@source": "emp[status: 1, $limit: 50, $offset: 0, $order: id DESC]"
```

---

## Tezkor Murojaat (Cheat Sheet)

### @source to'liq sintaksisi
```
alias[
  maydon: qiymat           → =
  maydon: !: qiymat        → !=
  maydon: > qiymat         → >
  maydon: < qiymat         → <
  maydon: qiymat1..qiymat2 → BETWEEN
  maydon: ~ pattern%       → ILIKE
  maydon: in (1, 2, 3)     → IN  (max 1000)
  maydon: null / !null     → IS NULL / IS NOT NULL
  maydon: 'O''Brien, Ali'  → = (har doim matn; ichidagi , .. > oddiy belgi)
  $or: [a: 1, b: 2]        → (a = 1 OR b = 2)

  $limit:  N               → LIMIT N  (max 10 000)
  $offset: N               → OFFSET N  (max 1 000 000)
  $order:  col [ASC|DESC]  → ORDER BY
  $join:   left|right|inner|full|cross
  $rel:    relation_nomi   → aniq relation tanlash
]
```

### @fields to'liq sintaksisi
```json
{
  "chiqish_nomi": "ustun_nomi",
  "chiqish_nomi": "FUNKSIYA(ustun)",
  "chiqish_nomi": "CASE WHEN ... THEN ... END",
  "chiqish_nomi": "parents(parent_col, id_col, [name])",
  "chiqish_nomi": "parents(parent_col, id_col, [name], 8)",
  "chiqish_nomi": "parents(parent_col, id_col, {key: col})",
  "chiqish_nomi": "parents(parent_col, id_col, name)",
  "chiqish_nomi": "count(*)",
  "chiqish_nomi": "count([field: value])",
  "chiqish_nomi": "max(col)",
  "chiqish_nomi": "min(col)",
  "chiqish_nomi": "sum([field: value].col)",
  "chiqish_nomi": "avg([field: value].col)"
}
```

### Relation kalitlari
```
"A->B"         LEFT JOIN  A → B
"A<-B"         RIGHT JOIN A → B
"A-><-B"       INNER JOIN A ↔ B
"A<->B"        FULL JOIN  A ↔ B
"A->B:nom"     Nom bilan aniq relation
```

### Chiqish formati
```json
{ "isOk": true,  "sql": "...", "params": {"p1": 1}, "total": "...", "totalParams": {...}, "message": "success" }
{ "isOk": false, "sql": null,  "params": null,       "message": "Xato..." }
```
