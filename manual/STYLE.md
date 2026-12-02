# Style of the manual

Read this before writing a page or a capture. `npm run manual:check` verifies
what a script can.

## Reader

An analyst in a ministry, an agency, a non-governmental organization or a
university: at ease with a
spreadsheet, not necessarily with a GIS. A GIS term is explained at its first
use, in italics, and in the glossary. No developer vocabulary (JSON, API,
server, hash) outside the chapter on the command line and R.

## Register

- English: short sentences, present tense, imperative for instructions, "you".
- French: present, imperative, « vous ».
- Spanish: present, imperative, « usted ».
- Numbered list: steps to carry out, in order. Bullets: an enumeration.
- Three callouts only: `callout-note` (to know), `callout-tip` (easier),
  `callout-important` (a wrong result, or lost work).
- One idea per paragraph; about four sentences at most.
- Adapt the texts of the AccessMod 5 manual to these rules; never paste them.
- Name the general case: a *facility*, a *service*. Health is an example
  among others (schools, water points, shelters, emergency response), except
  where the data are health facilities, as in the demo project.
- State units: times computed in seconds, entered in minutes, speeds in km/h.

## Words

- One term per notion, in `glossary.json`: the term in each language, its
  definition, and the variants not to use. Terms follow the labels of the
  interface (AccessMod 5 dictionary). Add the term before using it.
- One verb per action:

| Action | English | French | Spanish |
| --- | --- | --- | --- |
| Reach a screen, unfold a panel | open | ouvrir | abrir |
| Button, link | click | cliquer sur | hacer clic en |
| List of options | choose | choisir | elegir |
| Check box | check, uncheck | cocher, décocher | marcar, desmarcar |
| Text or number | enter | saisir | introducir |
| Mouse, held | drag | faire glisser | arrastrar |

- A name shown on the screen is always `{{< ui key >}}` (key of
  `catalog.json`), never typed: it is bold and follows the interface.
  A path is `{{< ui a >}} › {{< ui b >}}`.
- A value to enter, a column or a file name: `` `code` ``.

## Pages

A page of an analysis or a tool has, in this order: what it is for, what you
need, one section per part of the screen (figure, then its items), results
(class, content, unit). Every figure has a caption, an identifier `#fig-…` and
an alternative text in `fig-alt`, and is introduced by the text before it.

## Annotations

Drawn by `shots/overlay.ts` only; never by hand, never in an image editor.
Four elements, one meaning each:

| Element | Meaning | Drawing |
| --- | --- | --- |
| Mark | A control explained in the text | A disc with its number, in the left margin of the control, level with its first line; it hides no text |
| Frame | An area of several controls, or of cells | A 2 px rectangle, not filled, 4 px around; its number on its top left corner, top right when the left would hide text |
| Arrow | A drag, from a place to another | A 2 px line, a dot at the start, a head at the end |
| Fade | Not the subject | White at 60 % |

- No other shape, colour or line; no text in the image, so nothing to
  translate. An arrow never points at a control: a mark does.
- One colour, `#a3006f`: absent from the interface, contrast 7:1 with the
  number, readable in grey.
- One size: 1 pixel of the interface is 1 px on the site and half a point in
  the PDF (`figures.lua`); annotations of a wide capture grow as it shrinks.
- Numbers start at 1 in each figure, in reading order (top to bottom, left to
  right), 9 at most: otherwise, two figures. The same in every language.
- A figure with marks is followed by a list with one item per number, in
  order: `- {{< mark 2 >}} {{< ui key >}}: explanation.` A part of the screen
  without a label has a short bold name instead.
- The capture fails when a control is missing, a mark leaves the figure,
  overlaps another or breaks the reading order.
