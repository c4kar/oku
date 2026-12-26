# Oku

Tern içinde Electron ağırlığı olmadan çalışan, pedagojik öğrenme oturumlarını ve kalıcı bilgi grafiğini yöneten native öğrenme ortamı.

## Language

**Oku**:
Tern üzerinde çalışan, Electron içermeyen pedagojik öğrenme ortamı.
_Avoid_: Tern-LearnHarness, LH-Rust, client

**Pedagogical Loop (Öğrenme Döngüsü)**:
Measure (Ölçme) → Plan (Planlama) → Teach (Öğretim) → Practice (Pratik) aşamalarından oluşan bütünleşik öğrenme akışı.
_Avoid_: Lesson pipeline, chat flow

**Thinking Field (Düşünce Alanı)**:
Öğrenenin cevabının yanında akıl yürütmesini, belirsizliklerini ve tahminini kendi sözleriyle ifade ettiği alan.
_Avoid_: Scratchpad, comment box, rationale note

**Knowledge Graph (Bilgi Grafiği)**:
Oturumlar boyunca biriken önermeler (propositions) ve bunları birbirine bağlayan akıl yürütme zincirleri (reasoning chains) ağı.
_Avoid_: Note store, mastery database, vector DB

**Plan**:
Öğrenenin mevcut anlayışından hedefine giden yönlü bağımlılık grafiği (DAG).
_Avoid_: Syllabus, outline, todo list

**Session (Oturum)**:
Tek bir öğretim veya pratik sürecinin kalıcı kaydı.
_Avoid_: Thread, conversation, chat

**Surface App**:
Tern Surface Protocol üzerinden native arayüz çizen Rust uygulaması.
_Avoid_: TUI app, frontend, webview

**Wrapper Plugin**:
Tern komut paleti, kısayollar ve PTY pane açılışı için köprü görevi gören ince Luau eklentisi.
_Avoid_: Core plugin, runtime host
