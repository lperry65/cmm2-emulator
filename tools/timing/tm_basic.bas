' tm_basic: what plain BASIC costs, by TIMER. It writes to its own arrays, to page 3 and
' to tm_basic.dat, which it deletes. See README.md, also for why pages 3 and 4.
OPTION EXPLICIT
OPTION DEFAULT NONE
DIM INTEGER lines.out
DIM STRING first.mode
' ---- the result file, which is also shown on the console
SUB emit(s$)
  PRINT s$
  PRINT #1, s$
END SUB
SUB begin(unit$)
  first.mode = mode.now$()
  OPEN "tm_basic.csv" FOR OUTPUT AS #1
  emit "FORMAT,2"
  emit "PROGRAM,tm_basic"
  emit "UNIT," + unit$
  emit "FIRMWARE," + STR$(MM.INFO(VERSION), 1, 6)
  emit "CPU," + STR$(MM.INFO(CPUSPEED))
  emit "DATE," + DATE$ + " " + TIME$
END SUB
SUB finish
  emit "END," + STR$(lines.out)
  CLOSE #1
  set.mode first.mode
  PRINT "tm_basic.csv is written"
END SUB
SUB stop.with(why$)
  emit "STOPPED," + why$
  CLOSE #1
  set.mode first.mode
  PRINT "tm_basic stopped: "; why$
  END
END SUB
' ---- the display mode, as 1.8 for MODE 1,8
FUNCTION mode.now$()
  mode.now$ = STR$(MM.INFO(MODE))
END FUNCTION
SUB set.mode(m$)
  IF mode.now$() <> m$ THEN MODE VAL(FIELD$(m$, 1, ".")), VAL(FIELD$(m$, 2, "."))
END SUB
SUB use.mode(m$)
  LOCAL INTEGER i
  set.mode m$
  emit "MODE," + mode.now$()
  IF MM.INFO(MAX PAGES) < 4 THEN stop.with "there is no page 4"
  FOR i = 0 TO 4
    emit "PAGE," + STR$(i) + "," + HEX$(MM.INFO(PAGE ADDRESS i), 8)
  NEXT
END SUB
' ---- the memories there are: AXI RAM, SRAM1 and 2, SDRAM (and flash, which is only read)
FUNCTION inside(at%, size%, base%, length%) AS INTEGER
  inside = (at% >= base% AND at% + size% <= base% + length%)
END FUNCTION
SUB check.ram(at%, size%)
  IF size% > 0 THEN
    IF inside(at%, size%, &H24000000, &H80000) THEN EXIT SUB
    IF inside(at%, size%, &H30000000, &H40000) THEN EXIT SUB
    IF inside(at%, size%, &HD0000000, &H2000000) THEN EXIT SUB
  ENDIF
  stop.with "no memory at " + HEX$(at%, 8) + " for " + STR$(size%)
END SUB
CONST REPEATS = 16, BYTES = 16384
DIM INTEGER once(15), twice(15), store(BYTES \ 4), s, i, page.size
DIM FLOAT x
begin "us"
IF MM.INFO(EXISTS FILE "tm_basic.dat") THEN stop.with "tm_basic.dat is there: see README.md"
in.mode "1.8"
in.mode "8.12"
KILL "tm_basic.dat"
finish
END
SUB in.mode(m$)
  use.mode m$
  page.size = MM.HRES * MM.VRES
  IF m$ = "8.12" THEN page.size = page.size * 2
  check.ram MM.INFO(PAGE ADDRESS 3), page.size
  check.ram MM.INFO(PAGE ADDRESS 4), page.size
  check.ram PEEK(VARADDR store()), 2 * BYTES
  run.test "for_loop", 0, 20000
  run.test "int_sum", 0, 2000
  run.test "float_sum", 0, 2000
  run.test "memory_set", page.size, 1
  run.test "memory_copy", page.size, 1
  run.test "page_copy", page.size, 1
  run.test "save_data", 0, BYTES
  run.test "load_data", 0, BYTES
END SUB
' each test is timed for n and for 2n; the file has the lowest, middle and highest of each
SUB run.test(t$, size%, n%)
  LOCAL INTEGER r
  ' the console sends by interrupt: let it finish the lines before, so they are not in the figure
  PAUSE 40
  FOR r = 0 TO REPEATS - 1
    IF t$ = "load_data" THEN SAVE DATA "tm_basic.dat", PEEK(VARADDR store()), n%
    once(r) = time.of(t$, n%)
    IF t$ = "load_data" THEN SAVE DATA "tm_basic.dat", PEEK(VARADDR store()), 2 * n%
    twice(r) = time.of(t$, 2 * n%)
  NEXT
  SORT once()
  SORT twice()
  lines.out = lines.out + 1
  LOCAL STRING of.n$, of.2n$
  of.n$ = STR$(once(0)) + "," + STR$(once(REPEATS \ 2 - 1)) + "," + STR$(once(REPEATS - 1))
  of.2n$ = STR$(twice(0)) + "," + STR$(twice(REPEATS \ 2 - 1)) + "," + STR$(twice(REPEATS - 1))
  emit "RESULT,tm_basic," + t$ + ",-," + STR$(size%) + ",0," + STR$(n%) + "," + of.n$ + "," + of.2n$
END SUB
FUNCTION time.of(t$, n%) AS INTEGER
  LOCAL FLOAT began
  LOCAL INTEGER p3, p4, count, array
  p3 = MM.INFO(PAGE ADDRESS 3)
  p4 = MM.INFO(PAGE ADDRESS 4)
  count = page.size \ 2
  array = PEEK(VARADDR store())
  s = 0
  x = 0
  began = TIMER
  SELECT CASE t$
    CASE "for_loop"
      FOR i = 1 TO n%
      NEXT
    CASE "int_sum"
      FOR i = 1 TO n%
        s = s + i
      NEXT
    CASE "float_sum"
      FOR i = 1 TO n%
        x = x + 1.5
      NEXT
    CASE "memory_set"
      FOR i = 1 TO n%
        MEMORY SET SHORT p3, &HF024, count
      NEXT
    CASE "memory_copy"
      FOR i = 1 TO n%
        MEMORY COPY p4, p3, page.size
      NEXT
    CASE "page_copy"
      FOR i = 1 TO n%
        PAGE COPY 4 TO 3
      NEXT
    CASE "save_data"
      SAVE DATA "tm_basic.dat", array, n%
    CASE "load_data"
      LOAD DATA "tm_basic.dat", array
  END SELECT
  time.of = INT((TIMER - began) * 1000 + 0.5)
END FUNCTION
