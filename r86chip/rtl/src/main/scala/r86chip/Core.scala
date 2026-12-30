package r86chip

import chisel3._
import chisel3.util._

class CoreIO(d: CacheShape) extends Bundle {
  val i_addr = Output(UInt(32.W))
  val i_check = Output(Bool())
  val i_cancel = Output(Bool())
  val i_hit = Input(Bool())
  val i_word = Input(UInt(32.W))
  val i_error = Input(Bool())
  val d_addr = Output(UInt(32.W))
  val d_separate = Output(Bool())
  val d_hit = Input(Bool())
  val d_way = Input(UInt(d.wayBits.W))
  val d_word = Input(UInt(32.W))
  val d_words = Input(Vec(d.ways, UInt(32.W)))
  val d_words_valid = Input(Bool())
  val d_hits = Input(UInt(d.ways.W))
  val d_error = Input(Bool())
  val d_take = Output(Bool())
  val d_fill = Output(Bool())
  val d_fill_line = Output(UInt(27.W))
  val s_valid = Output(Bool())
  val s_word = Output(UInt(30.W))
  val s_way = Output(UInt(d.wayBits.W))
  val s_data = Output(UInt(32.W))
  val s_strb = Output(UInt(4.W))
  val quiet = Output(Bool())
  val busy = Input(Bool())
  val dev_valid = Output(Bool())
  val dev_addr = Output(UInt(32.W))
  val dev_wdata = Output(UInt(32.W))
  val dev_wstrb = Output(UInt(4.W))
  val dev_ready = Input(Bool())
  val dev_rdata = Input(UInt(32.W))
  val dev_error = Input(Bool())
  val trap = Output(Bool())
  val trap_pc = Output(UInt(32.W))
  val trap_cause = Output(UInt(4.W))
  val trap_value = Output(UInt(32.W))
  val retire_valid = Output(Bool())
  val retire_pc = Output(UInt(32.W))
  val retire_word = Output(UInt(32.W))
  val retire_bank = Output(Bool())
  val retire_write = Output(Bool())
  val retire_rd = Output(UInt(6.W))
  val retire_value = Output(UInt(32.W))
  // Event pulses for testbench counters; see `events` at the end of Core.
  val events = Output(UInt(16.W))
}

// F1 prediction, F2 instruction read, D decode (Front), then
//   A  operands, linear address, early arithmetic and branch correction
//   P  page translation and cache request
//   M  cache answer, access checks, jump table and RV arithmetic
//   X  x86 arithmetic and status, branch resolution and commit
//   W  register file and data cache writes
// A can forward simple arithmetic to the next address. M can use a
// preceding load directly from X, including for a dependent RV operation.
//
// Nothing before X changes architectural state. An absent cache line
// or a load that passed a store still in flight makes X start the word
// again from fetch (replay). X is never undone, so its effects are final.
// Words that change what A or M read (mappings, segments, the jump table)
// and accesses done by the word-access unit restart fetch behind them.
class Core(banks: Int, d: CacheShape, btbBits: Int) extends Module {
  require(banks == 1 || banks == 2)
  override def desiredName: String = "r86_core"
  val io = IO(new CoreIO(d))

  // Architectural state; rv32.rs defines it.
  val bank = RegInit(false.B)
  val runtimeReturn = RegInit(0.U(32.W))
  val guestReturn = RegInit(0.U(32.W))
  val exitReason = RegInit(0.U(12.W))
  val guestFlags = RegInit(0.U(32.W))
  val pendingFlags = RegInit(0.U(32.W))
  val windowFirst = RegInit(0.U(32.W))
  val windowBias = RegInit(0.U(32.W))
  val windowLen = RegInit(0.U(13.W))
  val windowDefault16 = Reg(Bool())
  // Each row holds CPL, the linear page tag, a native page and R/W.
  // Only the most recent fill can grant writes to one 64-byte line.
  // Two banks use 1024 rows with eight epoch bits. One bank fits the
  // whole table in a single 512 x 36 block with one epoch bit, so
  // every flush sweeps its rows.
  private val dataBits = if (banks == 1) 9 else 10
  private val dataTag = 22 - dataBits
  val dataTlb = new EpochTable(clock, dataBits, dataTag + 22,
    epochBits = if (banks == 1) 1 else 8)
  val writeLineValid = RegInit(false.B)
  val writeLine = Reg(UInt(26.W))
  // Four fetch rows (tag18, page20, X1) for the interpreter's code reads.
  val guestITlb = Module(new LutRam(2, 39))
  val guestITlbValid = RegInit(0.U(4.W))
  val guestBasePage = RegInit(0.U(20.W))
  val guestLimitPage = RegInit(0.U(20.W))
  // Only the two-bank ISA has translated links and a guest return stack.
  // Gate the read results as well as decode so neither RAM survives synthesis
  // in the interpreter. Native branch prediction is independent.
  private val links = (banks == 2).B
  val jt = new EpochTable(clock, 11, 61)
  // A conflicting execute translation can revoke one group of EIPs.
  // The table's global epoch still handles a complete mapping change.
  val jumpPages = RegInit(VecInit(Seq.fill(32)(0.U(8.W))))
  val jtSweeping = links && jt.sweeping
  // Guest return stack: (return EIP32, native30) rows.
  val ras = Module(new BlockRam(3, 62))
  val rasTop = RegInit(0.U(3.W))
  val rasCount = RegInit(0.U(4.W))
  val tick = RegInit(0.U(32.W))
  val guestContextValid = RegInit(false.B)
  val guestControl = RegInit(0.U(6.W))
  val guestCpl = guestControl(5, 4)
  val guestIdentity = RegInit(0.U(32.W))
  val segments = Module(new LutRam(3, 64))
  val csBase = Reg(UInt(32.W))
  val csLimit = Reg(UInt(32.W))
  val segmentRights = RegInit(VecInit(Seq.fill(6)(0.U(4.W))))
  val serviceVector = RegInit(0.U(32.W))
  val serviceActive = RegInit(false.B)
  val serviceRecord = RegInit(VecInit(Seq.fill(4)(0.U(32.W))))
  val eaRegisters = Reg(UInt(32.W))
  val eaConfigured = RegInit(false.B)
  val eaInfo = RegInit("hffffffff".U(32.W))
  val stopped = RegInit(false.B)
  val stoppedPC = RegInit(0.U(32.W))
  val stoppedCause = RegInit(0.U(4.W))
  val stoppedValue = RegInit(0.U(32.W))

  val front = Module(new Front(btbBits))
  val access = Module(new WordAccess(d))
  val md = Module(new MulDiv)
  val rf = Seq.fill(2)(Module(new LutRam(6, 32)))

  // Pipeline registers. `Done` says Result already holds the word's value;
  // `Ok` says an operand has been captured.
  val aQueued = RegInit(false.B)
  val aPC = Reg(UInt(32.W))
  val aWord = Reg(UInt(32.W))
  val aBank = Reg(Bool())
  val aError = Reg(Bool())
  val aPred = Reg(Bool())
  val aPredT = Reg(UInt(30.W))
  val aHit = Reg(Bool())
  val aPredWay = Reg(Bool())
  val aCounter = Reg(UInt(2.W))
  val pValid = RegInit(false.B)
  val pWord = Reg(UInt(32.W))
  val pResult = Reg(UInt(32.W))
  val pDone = Reg(Bool())
  val pWrite = Reg(Bool())
  val pRD = Reg(UInt(6.W))
  val pLinear = Reg(UInt(32.W))
  val mValid = RegInit(false.B)
  val mPC = Reg(UInt(32.W))
  val mWord = Reg(UInt(32.W))
  val mBank = Reg(Bool())
  val mError = Reg(Bool())
  val mPred = Reg(Bool())
  val mPredT = Reg(UInt(30.W))
  val mHit = Reg(Bool())
  val mPredWay = Reg(Bool())
  val mCounter = Reg(UInt(2.W))
  val mFixed = Reg(Bool())
  val mA = Reg(UInt(32.W))
  val mB = Reg(UInt(32.W))
  val mAok = Reg(Bool())
  val mBok = Reg(Bool())
  val mResult = Reg(UInt(32.W))
  val mDone = Reg(Bool())
  val mWrite = RegInit(false.B)
  val mRD = Reg(UInt(6.W))
  val mAddr = Reg(UInt(32.W))
  val mLinear = Reg(UInt(32.W))
  val xValid = RegInit(false.B)
  val xPC = Reg(UInt(32.W))
  val xWord = Reg(UInt(32.W))
  val xBank = Reg(Bool())
  val xPred = Reg(Bool())
  val xHit = Reg(Bool())
  val xPredWay = Reg(Bool())
  val xCounter = Reg(UInt(2.W))
  val xFixed = Reg(Bool())
  val xA = Reg(UInt(32.W))
  val xB = Reg(UInt(32.W))
  val xResult = Reg(UInt(32.W))
  val xDone = Reg(Bool())
  val xWrite = RegInit(false.B)
  val xRD = Reg(UInt(6.W))
  val xAddr = Reg(UInt(32.W))
  val xOffset = Reg(UInt(32.W))
  val xWay = Reg(UInt(d.wayBits.W))
  val xReason = Reg(UInt(3.W))
  val xReplay = Reg(Bool())
  val xPassed = Reg(Bool())
  val xBusError = Reg(Bool())
  val xSlow = Reg(Bool())
  val xSplit = Reg(Bool())
  val xTlbHit = Reg(Bool())
  val xJtHit = Reg(Bool())
  // Where the word goes if it jumps, and whether fetch was sent there. For
  // JAL, JALR, branches and XJT this is known in M.
  val xTarget = Reg(UInt(32.W))
  val xTargetOk = Reg(Bool())
  val xRasMatch = Reg(Bool())
  val xTargetBad = Reg(Bool())
  // Decided in M from the word alone: its fault if any, which unit gives its
  // value, and that unit's controls.
  val xStatic = Reg(Bool())
  val xCause = Reg(UInt(4.W))
  val xUnit = Reg(UInt(3.W))
  val xLane = Reg(UInt(2.W))
  val xControl = Reg(UInt(7.W))
  // XSHD can read the old CL alongside two dword operands.
  val guestCount = RegInit(0.U(5.W))
  val xSystem = Reg(Bool())
  val xEa = Reg(Bool())
  val xEaLegal = Reg(Bool())
  val xBlocked = RegInit(false.B)
  val wWrite = RegInit(false.B)
  val wRD = Reg(UInt(6.W))
  val wValue = Reg(UInt(32.W))
  // A committed store on its way into the cache.
  val sValid = RegInit(false.B)
  val sAddr = Reg(UInt(30.W))
  val sWay = Reg(UInt(d.wayBits.W))
  val sData = Reg(UInt(32.W))
  val sStrb = Reg(UInt(4.W))
  val flush = RegInit(false.B)
  val flushTarget = Reg(UInt(32.W))
  // A's own correction of fetch, one clock after the branch left A. The word
  // then in A is from the wrong path.
  val redo = RegInit(false.B)
  val redoTarget = Reg(UInt(32.W))

  // Set by X below.
  val xLeaves = Wire(Bool())
  val xRedirect = Wire(Bool())
  val live = !stopped
  // A follows the registered redirect at the same boundary as Front.
  val aValid = aQueued && !flush && live
  val aGo = Wire(Bool())
  val xFree = !xValid || !xBlocked || md.io.done
  val mGo = mValid && xFree
  val pGo = pValid && xFree

  val A = new Fields(aWord, links)
  val P = new Fields(pWord, links)
  val M = new Fields(mWord, links)
  val X = new Fields(xWord, links)

  // ---- D to A: issue ----
  // Decided here, a clock early, so A starts from registers: which register
  // each operand is, where its newest producer will be when the word is in A,
  // and the constant part of its memory address.
  val H = new Fields(front.io.head.word, links)
  val fromRF :: fromP :: fromM :: fromX :: fromW :: Nil = Enum(5)
  val aRA = Reg(UInt(6.W))
  val aRB = Reg(UInt(6.W))
  val aZeroA = Reg(Bool())
  val aZeroB = Reg(Bool())
  val aSrcA = Reg(UInt(3.W))
  val aSrcB = Reg(UInt(3.W))
  // Segment base plus displacement; aBaseOk is false while a segment named
  // by a register is still to be read (one extra clock in A).
  val aBase = Reg(UInt(32.W))
  val aBaseOk = Reg(Bool())
  val aLimit = Reg(UInt(32.W))
  val aRights = Reg(UInt(4.W))
  val headCross = links && !bank && H.is(0x7b) && H.f3 === 6.U && H.f7 === 0.U
  // Indexed GLD spends one A cycle on the shared Zba adder. Start
  // with the index and base, then read the old destination on port B.
  val scalePending = RegInit(false.B)
  val scaledBase = Reg(UInt(32.W))
  val headRA = Cat(headCross || bank,
    Mux(H.gld, Mux(H.indexed, H.index, H.base), Mux(H.gcmp, H.cmpLeft, H.rs1)))
  val headRB = Cat(H.crossStore || bank,
    Mux(H.gld, Mux(H.indexed, H.base, H.container), Mux(H.gcmp, H.cmpRight, H.rs2)))
  // The issue payload holds only when A is occupied and stalled.
  // A bubble may sample the head. Only aQueued consumes its validity.
  val aFree = !aValid || aGo
  val aDest = RegEnable(Cat(H.crossWrite || bank, H.dest), aFree)
  val aWrites = RegEnable(H.writes && H.dest =/= 0.U, aFree)
  // Where the newest producer of register r is after this clock edge. The
  // word now in A moves to P whenever a new word is issued.
  def olderProducer(r: UInt): UInt =
    Mux(pValid && pWrite && pRD === r, Mux(pGo, fromM, fromP),
      Mux(mValid && mWrite && mRD === r, Mux(mGo, fromX, fromM),
        Mux(xValid && xWrite && xRD === r, Mux(xLeaves, fromW, fromX), fromRF)))
  def producer(r: UInt): UInt =
    Mux(aValid && aWrites && aDest === r, fromP, olderProducer(r))
  def follow(src: UInt): UInt = MuxLookup(src, fromRF)(Seq(
    fromP -> Mux(pGo, fromM, fromP), fromM -> Mux(mGo, fromX, fromM),
    fromX -> Mux(xLeaves, Mux(xWrite, fromW, fromRF), fromX)))

  // ---- A: operands, small ALU, address ----
  // Keep the read address with its operand during a stall. W bypass
  // uses that same row, including when an indexed load selects its
  // old destination for the second read.
  val reread = Wire(Bool())
  def readOperand(port: LutRam, incoming: UInt, held: UInt, second: Boolean = false): UInt = {
    port.io.clk := clock
    val current = if (second) Mux(reread, aDest, held) else held
    val row = Mux(aFree, incoming, current)
    port.io.read_addr := row
    RegNext(Mux(wWrite && wRD === row, wValue, port.io.read_data))
  }
  def operand(src: UInt, zero: Bool, stored: UInt): (UInt, Bool) = {
    val value = Mux(zero, 0.U, MuxLookup(src, stored)(Seq(
      fromP -> pResult, fromM -> mResult, fromX -> xResult, fromW -> wValue)))
    val ok = zero || MuxLookup(src, true.B)(Seq(fromP -> pDone, fromM -> mDone, fromX -> xDone))
    (value, ok)
  }
  val (opA, okA) = operand(aSrcA, aZeroA, readOperand(rf(0), headRA, aRA))
  val (opB, okB) = operand(aSrcB, aZeroB, readOperand(rf(1), headRB, aRB, second = true))

  // Choose the early operation in D. Only the operand mux, scaling
  // and arithmetic depend on the forwarding results in A.
  val earlyB = RegEnable(H.earlyUsesB || H.indexed, aFree)
  val earlyKind = RegEnable(H.earlyKind, aFree)
  val smallB = Mux(earlyB, opB, A.immI)
  val scale = RegEnable(Mux(H.indexed, front.io.head.word(21, 20),
    Mux(H.zbaOk, H.f3(2, 1), 0.U)), aFree)
  val smallA = MuxLookup(scale, opA)(Seq(
    1.U -> Cat(opA(30, 0), 0.U(1.W)),
    2.U -> Cat(opA(29, 0), 0.U(2.W)),
    3.U -> Cat(opA(28, 0), 0.U(3.W))))
  val smallSub = earlyKind === 4.U
  val smallSum = smallA + Mux(smallSub, ~smallB, smallB) + smallSub.asUInt
  val smallValue = Mux(A.is(0x37), A.immU, Mux(A.is(0x17), aPC + A.immU,
    Mux(A.is(0x6f) || A.is(0x67), aPC + 4.U,
      MuxLookup(earlyKind, smallSum)(Seq(
        1.U -> (opA | smallB), 2.U -> (opA & smallB), 3.U -> (opA ^ smallB))))))
  val smallOk = A.early && (A.earlyConstant || (okA && (!A.earlyUsesB || okB)))

  // The native address or guest linear address is one addition after the
  // operand; the guest offset (for the limit check in M) is another.
  val aWindowLoad = RegEnable(H.windowLoad, aFree)
  val addressBase = Mux(A.indexed, scaledBase, opA)
  val offset = addressBase + A.displacement
  val linear = addressBase + Mux(aWindowLoad, windowBias, aBase)
  // Decode one page in parallel with the next address calculation.
  // A stalled P repeats the same synchronous lookup.
  dataTlb.readIndex := Mux(xFree, linear(11 + dataBits, 12), pLinear(11 + dataBits, 12))
  val fetchIndex = pLinear(13, 12)
  val eaFetchIndex = Wire(UInt(2.W))
  guestITlb.io.clk := clock
  guestITlb.io.read_addr := Mux(xValid && xEa, eaFetchIndex, fetchIndex)
  val itlbSlot = guestITlb.io.read_data
  val pFetch = RegEnable(A.probeFetch, xFree)
  val pTranslate = RegEnable(A.segmented || A.xtlook, xFree)
  val tlbPage = Mux(pFetch, itlbSlot(20, 1), dataTlb.payload(21, 2))
  val address = Mux(pTranslate, Cat(tlbPage, pLinear(11, 0)), pLinear)

  // A waits for an operand it needs now, for XEA32 ahead of it (whose
  // register write is only known at commit and which uses the cache port),
  // and while a table is being swept.
  // M may take the preceding result from X's input registers or
  // the next older result from W. Only a late result still in P
  // needs a bubble when the consumer can wait until M.
  val pArith = RegEnable((A.is(0x13) || A.is(0x33)) && !A.muldiv && !A.rvBitLate, xFree)
  val pBypass = pArith || RegEnable(A.windowRead || A.probe || (A.memory && !A.store && !A.gld), xFree)
  val pEa = RegEnable(A.ea, xFree)
  val pWindowWrite = RegEnable(A.window && !A.windowRead, xFree)
  val pRasOp = RegEnable(A.pushRet || A.xjt, xFree)
  val mArith = RegEnable(pArith, pGo)
  val mWindowWrite = RegEnable(pWindowWrite, pGo)
  val xWindowWrite = RegEnable(mWindowWrite, mGo)
  val mEa = RegEnable(pEa, pGo)
  val mRasOp = RegEnable(pRasOp, pGo)
  def readyInM(src: UInt, ok: Bool): Bool =
    ok || src =/= fromP || pBypass
  val useLeft = RegEnable((!H.earlyConstant && !H.glink) || H.jr, aFree)
  val useRight = RegEnable(!H.earlyConstant && !H.glink && !H.is(0x13) &&
    !H.is(0x03) && !H.xalui && !H.guestLoadD, aFree)
  val needLeft = RegEnable(H.needA || H.zbaOk, aFree)
  val needRight = RegEnable(H.zbaOk, aFree)
  val aWindowRead = RegEnable(H.windowRead, aFree)
  val aJt = RegEnable(H.xjt, aFree)
  // XEAINFO has no source registers or memory port. It reads the
  // preceding XEA's status in X, after that operation has retired.
  val aInfo = RegEnable(H.is(0x7b) && H.f3 === 1.U, aFree)
  val olderEa = (pValid && pEa) || (mValid && mEa) || (xValid && xEa)
  val aWait = scalePending || (useLeft && !readyInM(aSrcA, okA)) ||
    (useRight && !readyInM(aSrcB, okB)) || (needLeft && !okA) || (needRight && !okB) ||
    !aBaseOk || (olderEa && !aInfo) ||
    dataTlb.sweeping || jtSweeping ||
    (aWindowRead && ((pValid && pWindowWrite) || (mValid && mWindowWrite))) ||
    (aWindowLoad && xValid && xWindowWrite) ||
    (links && aJt && ((pValid && pRasOp) || (mValid && mRasOp)))
  aGo := aValid && !redo && !aWait && xFree
  // A segment selected by rs2 already holds decode for one cycle. Use
  // that cycle for its lookup instead of building a second segment port.
  val dynamicSegment = aValid && !aBaseOk
  val segmentIndex = Mux(dynamicSegment, opB(2, 0), H.initialSegment)
  segments.io.clk := clock
  segments.io.read_addr := segmentIndex
  val segmentBase = segments.io.read_data(63, 32)
  // The address fields need only hold for an occupied A with a
  // resolved segment. Empty slots and pending segment reads may
  // sample unused data without waiting for the fetch queue.
  when(aFree || dynamicSegment) {
    aBase := Mux(dynamicSegment, segmentBase,
      Mux(H.segmented, segmentBase + H.displacement, Mux(H.nativeMemory, H.displacement, 0.U)))
    aLimit := segments.io.read_data(31, 0)
    aRights := segmentRights(segmentIndex)
  }
  when(dynamicSegment && okB) { aBaseOk := true.B }

  // Correct branch direction and register jumps here. JR after a table
  // load often has a stale target. JALR with a displacement uses P's adder.
  def takenRV(kind: UInt, left: UInt, right: UInt): Bool = MuxLookup(kind, false.B)(Seq(
    0.U -> (left === right), 1.U -> (left =/= right),
    4.U -> (left.asSInt < right.asSInt), 5.U -> (left.asSInt >= right.asSInt),
    6.U -> (left < right), 7.U -> (left >= right)))
  val aTaken = takenRV(A.f3, opA, opB)
  val mFromWA = Reg(Bool())
  val mFromWB = Reg(Bool())
  val left = Mux(mAok, mA, Mux(mFromWA, wValue, xResult))
  val rightOperand = Mux(mBok, mB, Mux(mFromWB, wValue, xResult))
  // GCMP and native branches have the same operand readiness rule.
  // Status updates remain in X, independent of the direction decision.
  def cmp(lhs: UInt, rhs: UInt): Bool = Mux(mWord(19), lhs === rhs, lhs < rhs)
  val byteCmp = cmp(Mux(M.f3(0), left(15, 8), left(7, 0)), rightOperand(7, 0))
  val compare = Mux(M.f3(1), byteCmp,
    Mux(M.f3(0), cmp(left(15, 0), rightOperand(15, 0)), cmp(left, rightOperand))) ^ mWord(18)
  val mTaken = Mux(M.gcmp, compare, takenRV(M.f3, left, rightOperand))
  val xTaken = RegEnable(mTaken, mGo)
  val xLess = RegEnable(Mux(M.f3(0), left < rightOperand, left.asSInt < rightOperand.asSInt), mGo)
  val aJalr = A.jr && okA
  val aBranch = A.is(0x63) && okA && okB
  val aJump = aJalr || (aBranch && aTaken)
  // Only a direction reversal uses the conditional correction address.
  val aNext = Mux(aJalr, Cat(opA(31, 1), 0.U(1.W)), Mux(aPred, aPC + 4.U, aPC + A.immB))
  val aWrong = (aJalr || aBranch) && !aError && aNext(1, 0) === 0.U &&
    (aPred =/= aJump || (aJalr && aPredT =/= opA(31, 2)))
  redo := aGo && aWrong && !xRedirect
  when(aGo) { redoTarget := aNext }

  front.io.take := front.io.valid && aFree && !io.busy && live
  aSrcA := follow(aSrcA)
  aSrcB := follow(aSrcB)
  reread := aValid && scalePending && okA && okB
  when(reread) {
    scalePending := false.B
    scaledBase := smallSum
    // The word itself cannot be the producer of its old value.
    aRB := aDest
    aZeroB := false.B
    aSrcB := olderProducer(aDest)
  }
  when(front.io.take) { aQueued := true.B }
    .elsewhen(aGo || redo || flush || stopped) { aQueued := false.B }
  when(aFree) {
    aPC := front.io.head.pc
    aWord := front.io.head.word
    aBank := bank
    aError := front.io.head.error
    aPred := front.io.head.predicted
    aPredT := front.io.head.target
    aHit := front.io.head.hit
    aPredWay := front.io.head.way
    aCounter := front.io.head.counter
    aRA := headRA
    aRB := headRB
    scalePending := H.indexed
    aZeroA := headRA(4, 0) === 0.U
    aZeroB := headRB(4, 0) === 0.U
    aSrcA := producer(headRA)
    aSrcB := producer(headRB)
    aBaseOk := !H.guestRegisterSegment
  }

  // ---- P: page result and cache requests ----
  // When X is occupied the entire P/M pair holds, including RAM reads.
  // P advances when X has room. Only pValid needs the late issue
  // decision. An empty P cannot forward, request a fill or commit.
  when(xFree) {
    pValid := aGo
    pWord := aWord
    pResult := Mux(A.segmented, offset, smallValue)
    pDone := Mux(A.guestMemory, A.guestUpdate, smallOk)
    pWrite := aWrites
    pRD := aDest
    pLinear := linear
  }
  val pPC = RegEnable(aPC, xFree)
  val pBank = RegEnable(aBank, xFree)
  val pError = RegEnable(aError, xFree)
  val pPred = RegEnable(Mux(aWrong, aJump, aPred), xFree)
  val pPredT = RegEnable(aPredT, xFree)
  val pHit = RegEnable(aHit, xFree)
  val pPredWay = RegEnable(aPredWay, xFree)
  val pCounter = RegEnable(aCounter, xFree)
  val pFixed = RegEnable(aWrong, xFree)
  val pA = RegEnable(opA, xFree)
  val pB = RegEnable(opB, xFree)
  // A producer in X now will be in W during P. A producer in M now
  // will reach W with the consumer in M.
  val pLateA = RegEnable(!okA && aSrcA === fromX, xFree)
  val pLateB = RegEnable(!okB && aSrcB === fromX, xFree)
  val pFromWA = RegEnable(aSrcA === fromM, xFree)
  val pFromWB = RegEnable(aSrcB === fromM, xFree)
  val pAok = RegEnable(okA || aSrcA === fromX, xFree)
  val pBok = RegEnable(okB || aSrcB === fromX, xFree)
  val pLimit = RegEnable(aLimit, xFree)
  val pRights = RegEnable(aRights, xFree)
  // A supplied the guest offset in pResult. Check the segment in P
  // alongside translation so the limit subtraction and width test
  // finish before M selects the cache or the service path.
  val pWidth = RegEnable(A.accessWidth, xFree)
  val pRequired = RegEnable(A.probeRequired, xFree)
  val limitRoom = Cat(0.U(1.W), pLimit) - Cat(0.U(1.W), pResult)
  def fits(room: UInt): Bool = MuxLookup(pWidth, true.B)(Seq(
    1.U -> room(31, 0).orR,
    2.U -> (room(31, 2).orR || room(1, 0) === 3.U)))
  // Expand-down checks the opposite borrow and room up to UINT_MAX.
  val segmentOk = RegEnable((pRights(2, 0) & pRequired) === pRequired &&
    limitRoom(32) === pRights(3) && Mux(pRights(3), fits(~pResult), fits(limitRoom)), pGo)
  val hold = mValid && !mGo
  io.d_addr := Mux(access.io.steer, access.io.d_addr, Mux(hold, mAddr, address))
  // Both candidates must avoid the write row. Test the page offset
  // before translation and before the late hold decision.
  val rowBits = math.min(10, d.slotBits - 4)
  val storeRow = sAddr(rowBits - 1, 0)
  // A lane can also read the next beat, wrapping inside the line.
  val beforeStore = if (rowBits <= 3) storeRow - 1.U
    else Cat(storeRow(rowBits - 1, 3), storeRow(2, 0) - 1.U)
  def separate(a: UInt): Bool = {
    val row = a(rowBits + 1, 2)
    row =/= storeRow && (!a(1, 0).orR || row =/= beforeStore)
  }
  io.d_separate := !access.io.steer && separate(pLinear) && separate(mAddr)
  jt.readIndex := Mux(hold, mA(10, 0), pA(10, 0))

  // A has already waited for rs1 and older window updates. Check
  // bounds alongside the pointer addition so the next load can use M.
  val windowOffset = pA - windowFirst
  val width = MuxLookup(P.f3, 1.U(3.W))(Seq(1.U -> 2.U, 2.U -> 4.U))
  val inWindow = windowLen >= width && windowOffset <= windowLen - width
  val windowAddress = Mux(inWindow, pA + windowBias, 0.U)
  // Window loads use A for the native address. Qualify their raw
  // bytes in P, without crossing either the cursor or the cache line.
  val mWithin = RegEnable(!P.windowLoad ||
    (windowOffset < windowLen && !pLinear(31) && pLinear.orR), pGo)
  val mOp = RegEnable(P.windowLoad && P.f7(0), pGo)
  val mDefault16 = RegEnable(windowDefault16, pGo)
  val mNext = RegEnable(windowLen >= 2.U && windowOffset <= windowLen - 2.U &&
    !pLinear(4, 0).andR, pGo)
  val mThird = RegEnable(windowLen >= 3.U && windowOffset <= windowLen - 3.U &&
    !pLinear(4, 1).andR, pGo)

  // Keep the table answers with the cache request through stalls in M.
  val mDataTag = Reg(UInt(dataTag.W))
  val mDataRights = Reg(UInt(2.W))
  val mDataValid = Reg(Bool())
  val mFetchValid = Reg(Bool())
  val mFetchTag = Reg(UInt(18.W))
  val mFetchPresent = mFetchValid && mFetchTag === mLinear(31, 14)
  val mFetchRight = Reg(Bool())
  when(pGo) {
    mValid := true.B
    mPC := pPC
    mWord := pWord
    mBank := pBank
    mError := pError
    mPred := pPred
    mPredT := pPredT
    mHit := pHit
    mPredWay := pPredWay
    mCounter := pCounter
    mFixed := pFixed
    mA := Mux(pLateA, wValue, pA)
    mB := Mux(pLateB, wValue, pB)
    mFromWA := pFromWA
    mFromWB := pFromWB
    mAok := pAok
    mBok := pBok
    mResult := Mux(P.windowRead, windowAddress, pResult)
    mDone := pDone || (P.windowRead && !P.windowLoad)
    mWrite := pWrite
    mRD := pRD
    mAddr := address
    mLinear := pLinear
    mDataTag := dataTlb.payload(dataTag + 21, 22)
    mDataRights := dataTlb.payload(1, 0)
    mDataValid := dataTlb.live
    mFetchValid := guestITlbValid(fetchIndex)
    mFetchTag := itlbSlot(38, 21)
    mFetchRight := itlbSlot(0)
  }.elsewhen(mGo) { mValid := false.B }
  // ---- M: cache answer and guest qualification ----
  val mGuest = RegEnable(P.guestMemory, pGo)
  val mMemory = RegEnable(P.memory, pGo)
  val mWidth = RegEnable(pWidth, pGo)
  val mProbeWidth = RegEnable(P.probeWidth, pGo)
  val mProbeFetch = RegEnable(pFetch, pGo)
  val mRequired = RegEnable(pRequired, pGo)
  val mSpan = RegEnable(P.segmented && P.guestSpan, pGo)
  val mSigned = RegEnable(Mux(P.guestMemory, P.guestSigned, !P.f3(2)), pGo)
  val contextOk = guestContextValid && guestControl(0) && !guestControl(3)
  val dataPresent = mDataValid && mDataTag === Cat(guestCpl, mLinear(31, 12 + dataBits))
  def within(bits: Int): Bool = mProbeWidth === 0.U ||
    (mProbeWidth === 1.U && !mLinear(bits - 1, 0).andR) ||
    (mProbeWidth === 2.U && mLinear(bits - 1, 0) <= ((1 << bits) - 4).U)
  val lineWrite = writeLineValid && mLinear(31, 6) === writeLine && within(6)
  val dataRights = mDataRights | Cat(lineWrite, false.B)
  val tlbRightsOk = Mux(mProbeFetch, mFetchRight,
    (dataRights & mRequired(1, 0)) === mRequired(1, 0))
  val naturallyAligned = mProbeWidth === 0.U ||
    (mProbeWidth === 1.U && !mLinear(0)) ||
    (mProbeWidth === 2.U && mLinear(1, 0) === 0.U)
  val mSpanOk = Mux(mSpan, within(12), naturallyAligned)
  val mTlbHit = Mux(mProbeFetch, mFetchPresent, dataPresent) && tlbRightsOk && mSpanOk
  // Guest eligibility is checked above. Native RAM can span a page.
  val twoWords = (mWidth === 2.U && mAddr(1, 0) =/= 0.U) ||
    (mWidth === 1.U && mAddr(1, 0) === 3.U)
  val mSplit = twoWords && (M.store || mAddr(31) || mAddr(4, 2).andR)
  val mReason = Mux(!contextOk, 1.U(3.W),
    Mux(!segmentOk, 2.U(3.W), Mux(!mSpanOk, 3.U(3.W), Mux(!mTlbHit, 4.U(3.W), 0.U(3.W)))))
  val legalLoad = !M.gld || (mBank && M.readLegal)
  val guestOk = !mGuest || (legalLoad && mReason === 0.U)
  val slow = mMemory && guestOk && mWithin && (mSplit || mAddr(31))
  val cached = mMemory && guestOk && mWithin && !mSplit && !mAddr(31)
  val absent = cached && !io.d_hit && !io.d_error
  // Also check the second word for a spanning load or optional prefix
  // bytes. Conservatively replay any same-line dependency in these cases.
  val word = mAddr(31, 2)
  val spans = twoWords || (mOp && mAddr(1))
  def overlaps(addr: UInt): Bool =
    addr(29, 3) === word(29, 3) && (addr(2, 0) === word(2, 0) || spans)
  val passed = cached && !M.store &&
    ((xValid && X.memory && X.store && overlaps(xAddr(31, 2))) ||
     (sValid && overlaps(sAddr)) || !io.d_words_valid)
  // Issue a miss from X. This keeps an older redirect out of the
  // fill control. The cache cannot start until X drains anyway.
  io.d_fill := (xValid && !xStatic && xReplay && !xPassed) || access.io.d_fill
  io.d_fill_line := Mux(access.io.d_fill, access.io.addr(31, 5), xAddr(31, 5))
  io.d_take := (cached && mGo && !xRedirect) || access.io.d_take

  def extend(word: UInt, f: Fields): UInt = {
    val lane = word(15, 0)
    Mux(f.guestMemory,
      MuxLookup(f.guestWidth, word)(Seq(
        0.U -> Cat(Fill(24, f.guestSigned && lane(7)), lane(7, 0)),
        1.U -> Cat(Fill(16, f.guestSigned && lane(15)), lane))),
      MuxLookup(f.f3, word)(Seq(
        0.U -> Cat(Fill(24, lane(7)), lane(7, 0)),
        1.U -> Cat(Fill(16, lane(15)), lane),
        4.U -> lane(7, 0),
        5.U -> lane)))
  }
  // The word's jump target, and the return stack's opinion of an XJT.R. No
  // word that changes the return stack is ahead of an XJT in M.
  ras.io.clk := clock
  ras.read_enable := !ras.io.write_enable
  ras.io.read_addr := rasTop
  val rasTopEip = ras.io.read_data(61, 30)
  val rasTopNative = ras.io.read_data(29, 0)
  val mJt = links && M.xjt
  val mRasMatch = mJt && mWord(20) && rasCount =/= 0.U && rasTopEip === mA
  val directTarget = RegEnable(pPC + Mux(P.guestLink, P.linkOffset,
    Mux(P.is(0x6f), P.immJ, P.immB)), pGo)
  // A register jump can consume a late load exactly like a branch.
  // The displaced form already had its base in A.
  val displacedTarget = RegEnable(pA + P.immI, pGo)
  val indirectTarget = Mux(RegEnable(P.jr, pGo), left, displacedTarget) & "hfffffffe".U
  val mTarget = Mux(M.is(0x67), indirectTarget, Mux(mJt,
    Cat(Mux(mRasMatch, rasTopNative, jt.payload(29, 0)), 0.U(2.W)), directTarget))
  // A correction already selected the exact destination of a taken
  // branch or JR. Compare the candidates independently of the mux.
  val mTargetOk = mFixed || Mux(M.is(0x67), mPredT === indirectTarget(31, 2),
    Mux(mJt, Mux(mRasMatch, mPredT === rasTopNative, mPredT === jt.payload(29, 0)),
      mPredT === directTarget(31, 2)))
  // Faults that depend only on the word, its bank and (for a segment named
  // by a register) rs2, which such a word already had in A.
  def staticDecode(F: Fields, w: UInt, bk: Bool, b: UInt): Bool = {
    val f3 = F.f3
    val f7 = F.f7
    val rd = F.rd
    val rs1 = F.rs1
    val rs2 = F.rs2
    val hi = w(31, 20)
    val kind = f7(2, 0)
    val segment = F.guestSegment(b)
    // Dynamic selectors use the full rs2 value: 0x103 is illegal, not DS.
    val guestOk = Mux(F.guestOld,
      f3(1, 0) =/= 3.U && segment < 6.U &&
        (!F.guestRegisterSegment || (!b(31, 3).orR && f7(2, 0) === 0.U)) &&
        Mux(F.store, rd === 0.U && !f7(3) && !f7(4) && !F.guestRegisterSegment,
          (F.guestRegisterSegment || rs2 === 0.U) && (!f7(5) || f7(4))) &&
        (!f7(4) || (segment === 1.U && !f7(3))),
      F.guestLoadD || f3(1, 0) =/= 3.U || F.pushRet)
    val bad = WireDefault(true.B)
    switch(F.opcode) {
      is("h37".U, "h17".U, "h6f".U) { bad := false.B }
      is("h67".U) { bad := f3 =/= 0.U }
      is("h63".U) { bad := f3 === 2.U || f3 === 3.U }
      is("h13".U, "h33".U) {
        val base = f7 === 0.U || (f7 === "h20".U && f3 === 5.U) || F.rvSub ||
          (F.is(0x13) && f3 =/= 1.U && f3 =/= 5.U)
        bad := !(base || F.muldiv || F.zbaOk || F.rvZeroHalf || F.rvSign || F.rvBitLate)
      }
      is("h03".U, "h23".U) {
        bad := !(f3 <= 2.U || (!F.store && (f3 === 4.U || f3 === 5.U)) ||
          (links && !bk && f3 === 6.U))
      }
      is("h0f".U) { bad := f3 =/= 0.U && f3 =/= 1.U }
      is("h53".U) {
        val pair = F.windowLoad || f3 === 0.U || f3 === 4.U
        bad := bk || Mux(F.probe,
          f7(6, 3) > 2.U || segment >= 6.U || Mux(F.guestRegisterSegment, b(31, 3).orR, rs2 =/= 0.U),
          f7 > pair.asUInt || Mux(f3 === 3.U || f3 === 4.U, rd =/= 0.U, rs2 =/= 0.U))
      }
      is("h0b".U) {
        bad := Mux(f3 < 4.U,
          (f7(4) && f3 < 2.U) || Mux(f7(6), f7(5) || f7(3, 0).orR,
            (f7(5) && kind =/= 0.U && kind =/= 5.U) ||
              (kind === 7.U && (rs2 =/= 0.U || f7(5, 4) =/= 0.U))),
          Mux(f3 === 7.U, f7 =/= 1.U && (hi =/= 0.U || rs1(4)),
            hi =/= 0.U || (f3 === 4.U && rd =/= 0.U)))
      }
      is("h1b".U) { bad := F.incdec && hi =/= 1.U && hi =/= "hfff".U }
      is("h3b".U) {
        bad := Mux(f3 === 7.U, !bk || f7(0),
          f7 > 7.U || (f3 >= 5.U && (!f7(0) || rs2 =/= 1.U)))
      }
      is("h2b".U) {
        bad := MuxLookup(f3, true.B)(Seq(
          0.U -> (w(31, 24) =/= 0.U || w(21, 20) === 3.U),
          1.U -> (rd =/= 0.U || f7 > 1.U),
          2.U -> (rd =/= 0.U || hi =/= 0.U),
          3.U -> (rd =/= 0.U || rs1 =/= 0.U || hi =/= 0.U),
          4.U -> (rd =/= 0.U || f7 =/= 0.U),
          5.U -> (rd =/= 0.U || f7 =/= 0.U),
          6.U -> (rd >= 6.U || (f7 >= 8.U && (rd === 1.U || (f7 =/= 9.U && f7 =/= 11.U)))),
          7.U -> MuxLookup(f7, true.B)(Seq(
            0.U -> (rd =/= 0.U || rs2 =/= 0.U),
            1.U -> (rs2 =/= 0.U || rs1 >= 8.U),
            2.U -> (rd =/= 0.U || rs2 =/= 0.U)))))
      }
      is("h5b".U, "h07".U, "h27".U, "h47".U, "h77".U) {
        bad := !guestOk || (!links && F.pushRet)
      }
      is("h6b".U) {
        bad := !links || MuxLookup(f3, true.B)(Seq(
          0.U -> (rd =/= 0.U || w(31, 21) =/= 0.U),
          1.U -> (rd =/= 0.U || f7 =/= 0.U),
          2.U -> (rd =/= 0.U || hi > 1.U),
          3.U -> (rd =/= 0.U || rs1 =/= 0.U || hi =/= 0.U),
          4.U -> (!bk || rd =/= 0.U || rs1 =/= 0.U),
          5.U -> (rd =/= 0.U || hi =/= 0.U),
          6.U -> (rs1 =/= 0.U || hi =/= 0.U)))
      }
      is("h7b".U) {
        val banked = MuxLookup(f3, true.B)(Seq(
          4.U -> (bk || rd =/= 0.U || hi =/= 0.U),
          5.U -> (!bk || rd =/= 0.U || rs1 =/= 0.U),
          6.U -> (bk || rs2 =/= 0.U || f7 > 1.U || (f7 === 1.U && rs1 > 2.U)),
          7.U -> (bk || f7 =/= 0.U || rs2 =/= 0.U)))
        bad := MuxLookup(f3, (banks == 1).B || banked)(Seq(
          0.U -> false.B,
          1.U -> (rs1 =/= 0.U || hi =/= 0.U),
          2.U -> (rd =/= 0.U || hi =/= 0.U),
          3.U -> (rs1(4) || rs2 =/= 0.U)))
      }
    }
    Mux(F.gld, !bk || !F.readLegal,
      Mux(F.guestLink, !bk || Mux(F.gcmp, !w.orR, rs1 > 16.U), bad))
  }
  val mBad = staticDecode(M, mWord, mBank, mB) ||
    (M.window && M.f3 === 4.U && mA > 4096.U)
  // Never send a second beat into the device region, including a
  // transfer starting in the last RAM word.
  val deviceSpan = mAddr(31) || (mSplit && mAddr(30, 2).andR)
  val mMisaligned = M.nativeMemory && !mBad && deviceSpan &&
    (mSplit || (M.f3(1, 0) === 1.U && mAddr(0)))
  val mPcFault = mPC(1, 0) =/= 0.U
  val mTargetFault = !mBad && ((M.is(0x6f) && directTarget(1, 0) =/= 0.U) ||
    (M.is(0x67) && indirectTarget(1)))
  val mStatic = mPcFault || mError || mBad || mMisaligned || mTargetFault
  val mSystem = M.is(0x3b) || M.rvRotate || (M.is(0x2b) && M.f3 =/= 0.U) ||
    (M.is(0x6b) && M.f3 >= 1.U && M.f3 <= 3.U) ||
    (M.is(0x7b) && (M.f3 === 2.U || M.f3 === 4.U))
  val mEcall = mWord === "h00000073".U
  val mEbreak = mWord === "h00100073".U
  val mImmediate = M.is(0x13) || M.xalui
  val mCount = M.is(0x3b) && M.f7(0)
  val rhs = Mux(mImmediate, M.immI, rightOperand)
  val shiftAmount = Mux(mImmediate, M.rs2, rightOperand(4, 0))
  val right = (Cat(mWord(30) && left(31), left).asSInt >> shiftAmount).asUInt
  val rvShift = Mux(M.f3(2), right(31, 0), (left << shiftAmount)(31, 0))
  // A generates common pointer arithmetic early. M also handles
  // dependent integer operations when one operand was a load in M.
  val rvBase = MuxLookup(M.f3, rvShift)(Seq(
    0.U -> Mux(M.rvSub, left - rhs, left + rhs),
    2.U -> (left.asSInt < rhs.asSInt).asUInt,
    3.U -> (left < rhs).asUInt,
    4.U -> (left ^ rhs), 6.U -> (left | rhs), 7.U -> (left & rhs)))
  val mExtend = RegEnable(P.rvZeroHalf || P.rvSign, pGo)
  val signedExtend = RegEnable(P.rvSign, pGo)
  val extendByte = RegEnable(P.rvSign && !P.rs2(0), pGo)
  val rvExtended = Mux(extendByte, Cat(Fill(24, left(7)), left(7, 0)),
    Cat(Fill(16, signedExtend && left(15)), left(15, 0)))
  val rvResult = Mux(mExtend, rvExtended, rvBase)
  // Put all forwardable results in one X register. A and M consume it
  // directly, including a load when it hits. A service needs the guest
  // offset instead, even when the cache happened to contain the word.
  val mLoad = mMemory && !M.store
  val mReady = mDone || mArith || M.probe || (mLoad && !slow && !M.gld)
  val probeResult = Mux(guestContextValid && segmentOk && mTlbHit, mAddr, "hffffffff".U)
  val units = Seq(
    (M.is(0x0b) && M.f3 < 4.U) || M.xalui || M.gld || M.is(0x3b),
    M.memory && !M.store && !M.gld)
  // Align and extend each word while the tags compare. The one-hot hit
  // selects only the final result. WordAccess still needs the raw word.
  val loadValue = Mux1H(io.d_hits.asBools, io.d_words.map { word =>
    val aligned = (Cat(word(23, 0), word) >> Cat(mAddr(1, 0), 0.U(3.W)))(31, 0)
    val byte = aligned(7, 0)
    val half = aligned(15, 0)
    val second = aligned(15, 8)
    val third = aligned(23, 16)
    val skip = mNext && byte(7, 1) === 0x33.U
    val pair = mThird && skip && second(7, 1) === 0x33.U
    val address = (skip && byte(0)) || (pair && second(0))
    val operand = (skip && !byte(0)) || (pair && !second(0))
    val op = Cat(skip, !skip || pair, 0.U(6.W), address ^ mDefault16, operand ^ mDefault16,
      Mux(pair, third, Mux(skip, second, byte)))
    Mux(mOp, op, Mux(mWidth === 0.U || M.windowLoad, Cat(Fill(24, mSigned && byte(7)), byte),
      Mux(mWidth === 1.U, Cat(Fill(16, mSigned && half(15)), half), aligned)))
  })

  when(mGo) {
    xValid := true.B
    xPC := mPC
    xWord := mWord
    xBank := mBank
    xPred := mPred
    xHit := mHit
    xPredWay := mPredWay
    xCounter := mCounter
    xFixed := mFixed
    xA := Mux(M.gld, rightOperand, left)
    xB := Mux(M.incdec, 1.U, Mux(mCount, M.rs2, rhs))
    xStatic := mStatic
    xCause := Mux(mPcFault, 0.U, Mux(mError, 1.U, Mux(mTargetFault, 0.U,
      Mux(mMisaligned, Mux(M.store, 6.U, 4.U), Mux(mEcall, 11.U, Mux(mEbreak, 3.U, 2.U))))))
    xTargetBad := directTarget(1, 0) =/= 0.U
    xUnit := Mux(mReady, 0.U, Cat(!units.reduce(_ || _), Cat(units.reverse)))
    xLane := Mux(M.is(0x0b) || M.gcmp, M.f3(1, 0),
      Mux(M.is(0x3b) && M.f3 =/= 7.U, M.f7(2, 1), 0.U))
    // XALUI is XALU on the dword lane with an immediate, always committed.
    // funct3 7 is INC (imm 1) or DEC (imm -1): ADD or SUB of one, CF kept.
    xControl := Mux(M.xalui,
      Cat(0.U(1.W), M.incdec, 0.U(1.W), 1.U(1.W), Mux(M.incdec, Mux(mWord(31), 5.U(3.W), 0.U(3.W)), M.f3)), M.f7)
    when(M.gld) {
      xLane := M.lane
      xControl := Mux(M.copyLane, "h40".U, M.operation)
    }
    when(M.gcmp) { xControl := 13.U }
    xSystem := mSystem
    xEa := mEa
    xEaLegal := (M.f7 === 0.U || (!mBank && M.f7(6, 1) === 1.U)) &&
      !mError && mPC(1, 0) === 0.U
    // The slow units are mutually exclusive. Each releases the same
    // pipeline hold when it registers its result.
    xBlocked := mSystem || M.muldiv || M.ea || (slow && !mStatic) || (M.xtlook && dataTlb.sweeping)
    xOffset := mResult
    xResult := Mux(mLoad, Mux(mWithin, loadValue, "hffffffff".U),
      Mux(M.probe, probeResult, Mux(mArith && !mDone, rvResult, mResult)))
    xDone := mReady
    xWrite := mWrite
    xRD := mRD
    xAddr := mAddr
    xWay := io.d_way
    xReason := Mux(M.guestMemory, mReason, 0.U)
    xReplay := absent || passed
    xPassed := passed && !absent
    xBusError := cached && io.d_error
    xSlow := slow
    xSplit := mSplit
    xTlbHit := mTlbHit
    xJtHit := links && jt.live &&
      jt.payload(60, 30) === Cat(jumpPages(mA(16, 12)), guestCpl, mA(31, 11))
    xTarget := mTarget
    xTargetOk := mTargetOk
    xRasMatch := mRasMatch
  }.elsewhen(xLeaves) { xValid := false.B }

  // ---- X: execute and commit ----
  // Everything that depends only on the word was decided in M (xStatic,
  // xUnit, xControl, the immediate in xB, the jump target). X adds what
  // depends on operand values and on state.
  val a = xA
  val b = xB
  val flagsNow = guestFlags
  val f3 = X.f3
  val f7 = X.f7
  val rd = X.rd
  val rs1 = X.rs1
  val rs2 = X.rs2
  val store = X.store
  val xCondition = XFlags.condition(rs1, flagsNow)
  // Only GLD feeds the memory response to the status ALU.
  val (guestResult, guestStatus) = XFlags.alu(a, Mux(X.gld, xResult, b), xLane, xControl, flagsNow)
  val amount = xWord(31, 27)
  val doubleShift = links && f3 === 7.U
  val shiftCount = Mux(doubleShift, Mux(amount.orR, amount, guestCount), b(4, 0))
  // The two-clock guest funnel also rotates native dwords. Only a
  // guest operation may publish the computed status.
  val shiftKind = RegEnable(Mux(M.rvRotate, Mux(M.f3(2), 4.U, 3.U), M.f3), mGo)
  val (shiftResult, shiftStatus) = XFlags.shift(a, b, shiftCount, shiftKind, doubleShift, xWord(26), xLane, flagsNow)
  val merged = XFlags.merge(a, Mux(X.is(0x3b), shiftResult, guestResult), xLane)
  val strobes = (MuxLookup(X.accessWidth, 15.U(8.W))(Seq(
    0.U -> 1.U(8.W), 1.U -> 3.U(8.W))) << xAddr(1, 0))(7, 0)
  val storeData = (Cat(0.U(32.W), b) << Cat(xAddr(1, 0), 0.U(3.W)))(63, 0)

  val mStarted = RegInit(false.B)
  md.io.a := a
  md.io.b := b
  md.io.operation := f3
  md.io.start := xValid && X.muldiv && !mStarted && live
  md.io.abort := false.B
  when(md.io.start) { mStarted := true.B }

  // XEA32: the sequencer reads through the word-access unit, one registered
  // request at a time; its outcome is registered before the word completes.
  val eaEncodingValid = xEaLegal && !a(31, 8).orR && a(7, 6) =/= 3.U
  val eaEncodingOk = RegNext(eaEncodingValid)
  val eaFault = Reg(Bool())
  val eaOffset = Reg(UInt(32.W))
  val eaBad = Reg(UInt(32.W))
  val eaInfoNext = Reg(UInt(32.W))
  val eaRequest = RegInit(false.B)
  val eaAddress = Reg(UInt(32.W))
  val eaBeatDone = eaRequest && access.io.done
  val eaFinish = Wire(Bool())
  val eaCursor = RegEnable(M.ea && M.f7(1), mGo)
  val eaNarrow = RegEnable(M.ea && M.f7(1, 0) === 2.U, mGo)
  val ea = Ea32(xValid && xEa && eaEncodingValid && xBlocked && live,
    eaFinish, a, b, eaConfigured, eaRegisters, contextOk,
    eaCursor, eaNarrow, windowFirst, windowBias, windowLen,
    csBase, csLimit, segmentRights(1)(2), itlbSlot, guestITlbValid,
    eaBeatDone, access.io.rdata, access.io.error)
  eaFinish := ea.done
  eaFetchIndex := ea.fetchIndex
  eaRequest := ea.request && !eaBeatDone
  eaAddress := ea.address
  when(xValid && xEa && xBlocked && !eaEncodingValid) {
    xBlocked := false.B
  }
  when(ea.done) {
    xBlocked := false.B
    // A missed XEA32 preserves the old destination. Cancel its
    // producer before the dependent operand advances past X.
    xWrite := xWrite && ea.hit
  }
  when(xValid && xEa && xBlocked) {
    eaFault := ea.fault
    eaOffset := ea.offset
    eaBad := ea.badAddress
    eaInfoNext := ea.info
  }

  // Word-access sequence for a device word or an access spanning two words.
  // A spanning store first reads both words, so nothing is written unless
  // both are backed; then it writes them.
  val slowStep = RegInit(0.U(2.W))
  val slowError = Reg(Bool())
  val slowLow = Reg(UInt(32.W))
  val slowValue = Reg(UInt(32.W))
  // M has already qualified this address. A split or device word never
  // uses a speculative cache hit, a refill or a store replay.
  val slowNeeded = xSlow && !xStatic
  val slowRun = xValid && slowNeeded && xBlocked && live
  val slowHigh = xSplit && slowStep(0)
  val xHighWord = RegEnable(mAddr(31, 2) + 1.U, mGo)
  val slowWrite = store && (!xSplit || slowStep(1))
  access.io.valid := Mux(xEa, eaRequest && xValid, slowRun)
  access.io.addr := Mux(xEa, eaAddress,
    Cat(Mux(slowHigh, xHighWord, xAddr(31, 2)), 0.U(2.W)))
  access.io.wstrb := Mux(xEa || !slowWrite, 0.U, Mux(slowHigh, strobes(7, 4), strobes(3, 0)))
  access.io.wdata := Mux(slowHigh, storeData(63, 32), storeData(31, 0))
  access.io.d_hit := io.d_hit && io.d_words_valid
  access.io.d_way := io.d_way
  access.io.d_word := io.d_word
  access.io.d_error := io.d_error
  access.io.busy := io.busy || sValid
  access.io.dev_ready := io.dev_ready
  access.io.dev_rdata := io.dev_rdata
  access.io.dev_error := io.dev_error
  io.dev_valid := access.io.dev_valid
  io.dev_addr := access.io.d_addr
  // WordAccess spends a full clock in X before presenting a device
  // command. Keep the byte shifter off the peripheral write enables.
  io.dev_wdata := RegNext(access.io.wdata)
  io.dev_wstrb := RegNext(access.io.wstrb)
  when(slowRun && access.io.done) {
    val last = !xSplit || slowStep === Mux(store, 3.U, 1.U)
    when(access.io.error) {
      xBlocked := false.B
      slowError := true.B
    }.elsewhen(last) {
      xBlocked := false.B
      slowError := false.B
      val completed = extend((Cat(access.io.rdata, Mux(xSplit, slowLow, access.io.rdata)) >>
        Cat(xAddr(1, 0), 0.U(3.W)))(31, 0), X)
      slowValue := completed
      when(X.gld) { xResult := completed }
    }.otherwise {
      slowStep := slowStep + 1.U
      when(slowStep === 0.U) { slowLow := access.io.rdata }
    }
  }

  val xjtReturn = X.xjt && xWord(20)
  val charge = RegEnable(Mux(M.guestLink, mWord(11, 7) +& M.glink.asUInt, mWord(31, 20)), mGo)
  val tickExpired = !tick(31, 12).orR && tick(11, 0) < charge

  // A fault that depends on operand values or state. System words register
  // it in their first X clock and act in the second.
  val dynamic = WireDefault(false.B)
  // Value of the rarer words; the common units are selected by xUnit.
  val other = WireDefault(0.U(32.W))
  // `jump`: the next word is at `target`, not PC+4. `transfer`: that target
  // came from operands and its alignment is checked. `forced`: fetch starts
  // again behind this word whatever was predicted.
  val jump = WireDefault(false.B)
  val transfer = WireDefault(false.B)
  val forced = WireDefault(false.B)
  val target = WireDefault(xTarget)
  // Only B and XJcc have halfword displacements. Keep the word-aligned
  // link decision off the fault path into the next data access.
  val branchTaken = WireDefault(false.B)
  val conditional = X.is(0x63) || (X.is(0x7b) && f3 === 3.U) || X.guestLink
  val enterBank = WireDefault(false.B)
  val leaveBank = WireDefault(false.B)
  val statusWrite = WireDefault(false.B)
  val statusCommit = WireDefault(false.B)
  val statusValue = WireDefault(guestStatus)
  val flagsLoad = WireDefault(false.B)
  val flagsCommit = WireDefault(false.B)
  val storeCommitsFlags = WireDefault(false.B)
  val tlbFill = WireDefault(false.B)
  val tlbInvalidate = WireDefault(false.B)
  val tlbFlush = WireDefault(false.B)
  val tlbRegion = WireDefault(false.B)
  val contextWrite = WireDefault(false.B)
  val segmentWrite = WireDefault(false.B)
  val vectorWrite = WireDefault(false.B)
  val serviceReturn = WireDefault(false.B)
  val eaConfigure = WireDefault(false.B)
  val jtFill = WireDefault(false.B)
  val jtInvalidate = WireDefault(false.B)
  val jtPage = WireDefault(false.B)
  val jtFlush = WireDefault(false.B)
  val tickOp = WireDefault(false.B)
  val tickSet = WireDefault(false.B)

  // Recall only touches grants at commit. Keep this lookup off the A
  // address and P translation paths. No data or decoded bytes are stored.
  val saved = Module(new LutRam(4, 78))
  val liveWindows = RegInit(0.U(16.W))
  val updateWindow = xValid && live && xWindowWrite && !xStatic
  saved.io.clk := clock
  saved.io.read_addr := a(15, 12)
  saved.io.write_addr := windowFirst(15, 12)
  saved.io.write_enable := updateWindow && f3 === 4.U && f7(0) && a.orR
  saved.io.write_data := Cat(b(0), a(12, 0), windowBias, windowFirst)
  val recalled = saved.io.read_data
  val recalledAddress = a + recalled(63, 32)
  val recalledHit = liveWindows(a(15, 12)) && a - recalled(31, 0) < recalled(76, 64) &&
    !recalledAddress(31) && recalledAddress.orR

  switch(X.opcode) {
    is("h53".U) { other := Mux(recalledHit, recalledAddress, 0.U) }
    is("h6f".U, "h67".U) { jump := true.B; transfer := true.B }
    is("h63".U) { branchTaken := xTaken }
    is("h13".U, "h33".U) {
      val bit = b(4, 0)
      val mask = (1.U(32.W) << bit)(31, 0)
      val count = Mux(!a.orR, 32.U, PriorityEncoder(Mux(bit(0), a, Reverse(a))))
      val bytes = a.asTypeOf(Vec(4, UInt(8.W)))
      val orc = Cat(bytes.reverse.map(v => Fill(8, v.orR)))
      // Only the late operations select this result. The others already
      // have a forwarded value in xResult.
      switch(f7) {
        is(1.U) { other := md.io.result }
        is(5.U) { other := Mux(xLess ^ f3(1), a, b) }
        is("h20".U) { other := Mux(f3 === 4.U, a ^ ~b, Mux(f3(0), a & ~b, a | ~b)) }
        is("h30".U) {
          other := Mux(X.rvRotate, shiftResult, Mux(bit(1), PopCount(a), count))
        }
        is("h14".U) { other := Mux(f3(2), orc, a | mask) }
        is("h24".U) { other := Mux(f3(2), a(bit), a & ~mask) }
        is("h34".U) { other := Mux(f3(2), Cat(bytes), a ^ mask) }
      }
    }
    is("h0f".U) { forced := f3 === 1.U } // FENCE.I discards prefetched words. Stores snoop I tags.
    is("h0b".U) {
      when(f3 < 4.U) {
        statusWrite := !f7(6); statusCommit := f7(3)
      }.otherwise {
        switch(f3) {
          is(4.U) { flagsLoad := true.B }
          is(5.U) { other := (a & "hfffff72a".U) | flagsNow }
          is(6.U) { other := a; flagsCommit := true.B }
          is(7.U) { other := Mux(f7(0), XFlags.condition(b, a), xCondition).asUInt }
        }
      }
    }
    is("h1b".U) { statusWrite := true.B; statusCommit := true.B }
    is("h3b".U) {
      statusWrite := shiftCount.orR; statusCommit := true.B
      statusValue := shiftStatus
    }
    is("h2b".U) {
      // Words that change what A reads restart fetch behind them.
      forced := f3 =/= 0.U && f3 =/= 7.U
      switch(f3) {
        is(0.U) { other := Mux(xTlbHit, xAddr, "hffffffff".U) }
        is(1.U) {
          dynamic := Mux(f7(0), b(11, 3).orR || b(1, 0).orR,
            b(11, 2).orR && b(11, 0) =/= 9.U)
          tlbFill := true.B
        }
        is(2.U) { tlbInvalidate := true.B }
        is(3.U) { tlbFlush := true.B }
        is(4.U) {
          dynamic := a(11, 0) =/= 0.U || b(11, 0) =/= 0.U || a > b
          tlbRegion := true.B
        }
        is(5.U) {
          dynamic := a(31, 6) =/= 0.U
          contextWrite := true.B
        }
        is(6.U) { segmentWrite := true.B }
        is(7.U) {
          when(f7 === 0.U) {
            dynamic := a(1, 0) =/= 0.U
            vectorWrite := true.B
          }.elsewhen(f7 === 1.U) {
            other := MuxLookup(rs1, 0.U(32.W))((0 until 4).map(n => n.U -> serviceRecord(n)) ++ Seq(
              4.U -> guestControl, 5.U -> guestIdentity, 6.U -> serviceVector, 7.U -> serviceActive.asUInt))
          }.elsewhen(f7 === 2.U) {
            dynamic := !serviceActive
            jump := true.B; transfer := true.B; forced := true.B
            target := Mux(rs1 === 0.U, serviceRecord(0), a)
            serviceReturn := true.B
          }
        }
      }
    }
    is("h5b".U, "h07".U, "h27".U, "h47".U, "h77".U) {
      // Register write and status commit apply only when the access succeeds.
      storeCommitsFlags := X.guestOld && store && f7(5)
    }
    is("h6b".U) {
      when(links) {
        switch(f3) {
          // XJT rs1: continue at the native target filled for guest EIP rs1,
          // or at PC+4 when the table has none. XJT.R (imm 1) first pops the
          // return stack and uses its entry when the EIP matches.
          is(0.U) { jump := xRasMatch || xJtHit }
          is(1.U) {
            dynamic := b(1, 0) =/= 0.U
            jtFill := true.B; forced := true.B
          }
          is(2.U) {
            jtInvalidate := !xWord(20)
            jtPage := xWord(20)
            forced := true.B
          }
          is(3.U) { jtFlush := true.B; forced := true.B }
          is(4.U) {
            // XTICK n: spend n guest instructions, or leave bank 1 with reason
            // 0xfff and this word's own PC recorded.
            tickOp := true.B
            when(tickExpired) { jump := true.B; forced := true.B; target := runtimeReturn }
          }
          is(5.U) { tickSet := true.B }
          is(6.U) { other := tick }
        }
      }
    }
    is("h7b".U) {
      switch(f3) {
        is(0.U) { other := eaOffset }
        is(1.U) { other := eaInfo }
        is(2.U) {
          dynamic := a(1, 0) =/= 0.U || a > "hffffffe0".U
          eaConfigure := true.B
        }
        // XJcc's rd bits are a B-immediate, not a register write.
        is(3.U) { branchTaken := xCondition }
        is(4.U) {
          enterBank := links; jump := links; forced := links; transfer := links; target := a
        }
        is(5.U) { leaveBank := links; jump := links; forced := links; target := runtimeReturn }
        is(6.U) {
          other := Mux(f7 === 1.U, MuxLookup(rs1, 0.U)(Seq(
            0.U -> exitReason, 1.U -> guestReturn, 2.U -> "h42320007".U)), a)
        }
        is(7.U) { other := a }
      }
    }
  }
  when(X.gld) {
    statusWrite := !X.copyLane
    statusCommit := true.B
  }
  val taken = branchTaken || (X.gcmp && xTaken) || (X.glink && (rs1(4) || xCondition))
  when(X.guestLink) {
    statusWrite := X.gcmp
    statusCommit := X.gcmp
    tickOp := taken
    when(taken && tickExpired) { forced := true.B; target := runtimeReturn }
  }
  when(conditional) { jump := taken }
  val value = Mux1H(Seq(xDone -> xResult,
    xUnit(0) -> merged, xUnit(1) -> slowValue, xUnit(2) -> other))

  // System words take two clocks: operand checks are registered first.
  val dynamicR = Reg(Bool())
  val misalignedR = Reg(Bool())
  when(xValid && xBlocked && (xSystem || X.xtlook) && !dataTlb.sweeping && !jtSweeping) {
    xBlocked := false.B
    dynamicR := dynamic
    misalignedR := target(1, 0) =/= 0.U
  }
  // Fault of the word in X: static (from M), or from values. A jump target
  // from operands must be word aligned.
  val valueFault = Mux(xSystem, dynamicR, xEa && (!eaEncodingOk || eaFault))
  val targetFault = !valueFault && Mux(xSystem, transfer && misalignedR, branchTaken && xTargetBad)
  val fault = xStatic || valueFault || targetFault
  val cause = Mux(xStatic, xCause, Mux(targetFault, 0.U, Mux(xEa && eaEncodingOk, 5.U, 2.U)))
  // All fault operands are held until commit. Only JAL and JALR
  // can report their target as a static fault on an aligned PC.
  val staticValue = MuxLookup(xCause, xPC)(Seq(
    0.U -> Mux(xPC(1, 0) === 0.U, xTarget, xPC),
    2.U -> xWord, 4.U -> xAddr, 6.U -> xAddr, 11.U -> 0.U))
  val faultValue = Mux(xStatic, staticValue,
    Mux(targetFault, target, Mux(xEa && eaEncodingOk, eaBad, xWord)))

  // A guest miss enters software before any other effect of this word.
  // M only sets a reason for guest memory. Such a word can only
  // have a static instruction fault.
  val guestMiss = !xStatic && xReason =/= 0.U
  val serviceBlocked = serviceVector === 0.U || serviceActive
  val serviceEnter = guestMiss && !serviceBlocked
  // M only sets replay, bus error and slow-path requests on accesses
  // that passed the guest checks.
  val replay = !xStatic && !xBusError && xReplay
  val busFault = !xStatic && (xBusError || (xSlow && slowError))
  // MulDiv.done is itself registered and pulses only for the current word.
  xLeaves := xValid && xFree && live
  val stop = fault || busFault || (guestMiss && serviceBlocked)
  val commit = xLeaves && !stop && !replay
  // Effects apply unless the word only enters the service.
  val effect = commit && !serviceEnter
  val nextPC = Mux(jump, target, xPC + 4.U)
  // Only JAL, JALR, branches and XJT jump without `forced`; their target was
  // compared in M.
  val mismatch = Mux(jump, !(xPred && xTargetOk), xPred)
  xRedirect := xLeaves && !stop &&
    (replay || serviceEnter || forced || xSlow || mismatch)
  flush := xRedirect
  flushTarget := Mux(replay, xPC, Mux(serviceEnter, serviceVector, nextPC))

  front.io.flush := flush || redo
  front.io.flush_target := Mux(flush, flushTarget, redoTarget)
  front.io.stopped := stopped
  front.io.i_hit := io.i_hit
  front.io.i_word := io.i_word
  front.io.i_error := io.i_error
  io.i_addr := front.io.i_addr
  // Queue the missing line as soon as the last older word has issued.
  // The cache waits for the last possible data access before starting.
  // Drop a pending request on redirection or an older slow access.
  io.i_check := front.io.i_check && (io.i_hit || io.i_error || (!front.io.valid && live))
  io.i_cancel := flush || redo || stopped || access.io.active
  // Training of the target table. A conditional branch keeps a two-bit
  // counter in its row, created when it is first taken; JALR keeps its last
  // target; a row found on a word that is not a branch is removed.
  val isJal = X.is(0x6f)
  val isJalr = X.is(0x67)
  val counted = Mux(taken, Mux(xCounter === 3.U, 3.U, xCounter + 1.U),
    Mux(xCounter === 0.U, 0.U, xCounter - 1.U))
  val offTarget = xPred && !xTargetOk
  val trainBranch = conditional && Mux(xHit, counted =/= xCounter || (taken && (xFixed || offTarget)), taken)
  // A successful XWOP identifies the first indirect dispatch. Prefix
  // handlers fetch another opcode with XWBYTE and use the same jump.
  // Only reuse an existing dispatch row for those byte reads, since
  // ordinary operands also use XWBYTE.
  val nativeRet = !xBank && xWord === "h00008067".U
  val indirect = !xBank && isJalr && rd === 0.U && !nativeRet
  val readByte = effect && X.windowLoad
  val haveByte = RegInit(false.B)
  val readOp = RegEnable(X.f7(0), false.B, readByte)
  when(readByte) { haveByte := !xResult(31) }
  when(effect && indirect) { haveByte := false.B }
  front.io.opcode := RegEnable(xResult(7, 0), 0.U, readByte)
  val wasDispatch = indirect && xHit && xCounter === 2.U
  val dispatch = indirect && haveByte && (readOp || wasDispatch)
  // A cursor miss supplies no byte to train. Retain the association.
  val trainJalr = isJalr && (!xHit || xFixed || mismatch) && (!wasDispatch || haveByte)
  // Decode may have supplied the correct target despite a table miss.
  val trainJal = isJal && (!xHit || !xCounter(1) || offTarget)
  val stray = xHit && !(isJal || isJalr || conditional)
  // Send training alongside W. Fetch validates every prediction, so it
  // need not wait for this write. Keep commit off the predictor RAM pins.
  front.io.train := RegNext(effect && (trainBranch || trainJalr || trainJal || stray), false.B)
  front.io.train_pc := RegNext(xPC)
  front.io.train_live := RegNext(!stray)
  front.io.train_way := RegNext(xPredWay)
  // A firmware RET often has many callers. The last committed bank-0 ra
  // can be stale after a recent restore. X still checks the actual JALR.
  front.io.native_ra := RegEnable(wValue(31, 2), 0.U(30.W), wWrite && wRD === 1.U)
  front.io.train_row := RegNext(Cat(nativeRet || dispatch, xTarget(31, 2),
    Mux(conditional, Mux(xHit, counted, 2.U(2.W)), Cat(true.B, !dispatch))))
  // The return stack is synchronous. A waits behind an older push/pop,
  // but speculative decode can arrive one cycle before the new top.
  val rasMoving = RegNext(effect && (X.pushRet || xjtReturn), false.B)
  front.io.ras_valid := links && rasCount =/= 0.U && !rasMoving
  front.io.ras_native := Mux(links, rasTopNative, 0.U)
  // A pending fill stops decode. Register-only operations can finish
  // while the sequencer borrows the data port for the I-line snoop.
  // XEA owns the same port as a load. A store releases it after S.
  val aPort = RegEnable(H.memory || H.ea, aFree)
  val pPort = RegEnable(aPort, xFree)
  val mPort = RegEnable(pPort, pGo)
  val xPort = RegEnable(mPort, mGo)
  val usingPort = (aValid && aPort) || (pValid && pPort) ||
    (mValid && mPort) || (xValid && xPort)
  io.quiet := (!usingPort || access.io.active) && !sValid

  // Non-transfer system writes have only static and registered
  // operand faults. Keep the branch, ALU and memory fault paths off
  // their enables. A system word holds X for the operand check.
  val systemWrite = xValid && live && xSystem && !xBlocked && !xStatic && !dynamicR
  // Table write ports, driven from X's operands.
  val itlbIndex = a(13, 12)
  val itlbMask = UIntToOH(itlbIndex, 4)
  guestITlb.io.write_enable := systemWrite && tlbFill && f7(0)
  guestITlb.io.write_addr := itlbIndex
  guestITlb.io.write_data := Cat(a(31, 14), b(31, 12), b(2))
  segments.io.write_enable := systemWrite && segmentWrite
  segments.io.write_addr := rd(2, 0)
  segments.io.write_data := Cat(a, b)
  dataTlb.writeIndex := a(11 + dataBits, 12)
  dataTlb.writePayload := Cat(guestCpl, a(31, 12 + dataBits), b(31, 12), b(1, 0))
  jt.writeIndex := a(10, 0)
  val page = a(16, 12)
  jt.writePayload := Cat(jumpPages(page), guestCpl, a(31, 11), b(31, 2))
  ras.io.write_enable := false.B
  ras.io.write_addr := rasTop + 1.U
  ras.io.write_data := Cat(b, xPC(31, 2) + X.immS(29, 0))

  when(xLeaves) {
    mStarted := false.B
    slowStep := 0.U
  }
  when(xLeaves && stop) {
    stopped := true.B
    stoppedPC := xPC
    stoppedCause := Mux(fault, cause, Mux(busFault, Mux(store, 7.U, 5.U), 12.U))
    stoppedValue := Mux(fault, faultValue, Mux(busFault, xAddr, xOffset))
  }
  when(commit && serviceEnter) {
    serviceRecord(0) := xPC
    serviceRecord(1) := xOffset
    serviceRecord(2) := xWord
    serviceRecord(3) := xReason
    serviceActive := true.B
  }
  val tickLeave = tickOp && tickExpired
  when(updateWindow) {
    when(f3 === 3.U) {
      windowFirst := a
      windowBias := b
      windowLen := 0.U
    }
    when(f3 === 4.U) {
      windowLen := a(12, 0)
      windowDefault16 := b(0)
      when(!a.orR) {
        liveWindows := 0.U
      }.elsewhen(f7(0)) {
        liveWindows := liveWindows | UIntToOH(windowFirst(15, 12), 16)
      }
    }
    when(X.recall && recalledHit) {
      windowFirst := recalled(31, 0)
      windowBias := recalled(63, 32)
      windowLen := recalled(76, 64)
      windowDefault16 := recalled(77)
    }
  }
  when(systemWrite && eaConfigure) {
    eaRegisters := a
    eaConfigured := true.B
    eaInfo := "hffffffff".U
  }
  when(effect) {
    when(xEa) { eaInfo := eaInfoNext }
    when(statusWrite) {
      pendingFlags := statusValue
      when(statusCommit) { guestFlags := statusValue }
    }
    when(flagsLoad) {
      guestFlags := a & "h8d5".U
      pendingFlags := a & "h8d5".U
    }
    when(flagsCommit || storeCommitsFlags) { guestFlags := pendingFlags }
    when(leaveBank || (tickLeave && !X.gcmp)) { pendingFlags := flagsNow }
    when(tickOp && !tickExpired) { tick := tick - charge }
    when(tickSet) { tick := a }
    when(jtFill || jtInvalidate) { jt.write := true.B; jt.writeLive := jtFill }
    when(jtFlush || (jtPage && jumpPages(page).andR)) {
      jt.flush := true.B
      jumpPages.foreach(_ := 0.U)
    }.elsewhen(jtPage) {
      jumpPages(page) := jumpPages(page) + 1.U
    }
    when(X.pushRet) {
      ras.io.write_enable := true.B
      rasTop := rasTop + 1.U
      when(!rasCount(3)) { rasCount := rasCount + 1.U }
    }
    when(xjtReturn && rasCount =/= 0.U) {
      rasTop := rasTop - 1.U
      rasCount := rasCount - 1.U
    }
  }
  when(systemWrite) {
    when(tlbFill) {
      // The native aperture is checked when a mapping is published, so no
      // range check sits in the hit path.
      val allowed = b(31, 12) >= guestBasePage && b(31, 12) < guestLimitPage
      when(f7(0)) {
        guestITlbValid := (guestITlbValid & ~itlbMask) | Mux(allowed, itlbMask, 0.U)
      }.otherwise {
        writeLineValid := allowed && b(3)
        writeLine := a(31, 6)
        dataTlb.write := true.B
        dataTlb.writeLive := allowed
      }
    }
    when(tlbInvalidate) {
      writeLineValid := false.B
      dataTlb.write := true.B
      guestITlbValid := guestITlbValid & ~itlbMask
    }
    when(tlbRegion) {
      guestBasePage := a(31, 12)
      guestLimitPage := b(31, 12)
    }
    val newSpace = !guestContextValid || guestIdentity =/= b || guestControl(3, 0) =/= a(3, 0)
    val changed = contextWrite && (newSpace || guestCpl =/= a(5, 4))
    // The return stack carries no CPL tag.
    when(jtFlush || jtInvalidate || jtPage || changed) { rasCount := 0.U }
    when(contextWrite) {
      when(changed) { segmentRights.foreach(_ := 0.U) }
      guestContextValid := true.B
      guestControl := a(5, 0)
      guestIdentity := b
    }
    // Only data rows can survive a protected-mode CPL change.
    when(tlbFlush || tlbRegion || changed) {
      writeLineValid := false.B
      guestITlbValid := 0.U
      when(!changed || newSpace || !contextOk) { dataTlb.flush := true.B }
    }
    when(segmentWrite) {
      when(rd === 1.U) { csBase := a; csLimit := b }
      segmentRights(rd(2, 0)) := f7(3, 0)
    }
    when(vectorWrite) { serviceVector := a }
  }
  when(effect) {
    when(serviceReturn) { serviceActive := false.B }
    when(links && enterBank) {
      bank := true.B
      runtimeReturn := xPC + 4.U
    }
    when(links && (leaveBank || tickLeave)) {
      bank := false.B
      guestReturn := Mux(X.guestLink, xTarget - 4.U, Mux(tickOp, xPC, xPC + 4.U))
      exitReason := Mux(tickOp, "hfff".U, xWord(31, 20))
    }
  }

  // ---- W: register file and data cache writes ----
  // Use the destination tracked for forwarding. An XEA32 miss has
  // already cancelled its write while X was blocked.
  wWrite := effect && xWrite
  wRD := xRD
  // Keep the last committed value while X stalls the P and M users.
  when(xLeaves) { wValue := value }
  // Capture on the same edge as W, including writes from bank 0.
  when(effect && xWrite && xRD === Cat(true.B, 9.U(5.W))) {
    guestCount := value(4, 0)
  }
  rf.foreach { ram =>
    ram.io.write_enable := wWrite
    ram.io.write_addr := wRD
    ram.io.write_data := wValue
  }
  // Both halves of a split store use the same registered W port as
  // an ordinary store. WordAccess waits for W before its next probe.
  sValid := access.io.s_valid || (effect && X.memory && store && !xSlow)
  sAddr := Mux(access.io.s_valid, access.io.addr(31, 2), xAddr(31, 2))
  sWay := Mux(access.io.s_valid, access.io.s_way, xWay)
  sData := Mux(access.io.s_valid, access.io.wdata, storeData(31, 0))
  sStrb := Mux(access.io.s_valid, access.io.wstrb, strobes(3, 0))
  io.s_valid := sValid
  io.s_word := sAddr
  io.s_way := sWay
  io.s_data := sData
  io.s_strb := sStrb

  // Words behind a redirect or a stop never reach X.
  when(xRedirect || (xLeaves && stop) || stopped) {
    pValid := false.B
    mValid := false.B
    xValid := false.B
  }

  // Retirement and the stop report, registered. The report follows the last
  // retirement by a clock.
  val rValid = RegNext(commit, false.B)
  val rPC = RegNext(xPC)
  val rWord = RegNext(xWord)
  val rBank = RegNext(xBank)
  io.retire_valid := rValid
  io.retire_pc := rPC
  io.retire_word := rWord
  io.retire_bank := rBank
  io.retire_write := wWrite
  io.retire_rd := wRD
  io.retire_value := wValue
  io.trap := RegNext(stopped, false.B)
  io.trap_pc := stoppedPC
  io.trap_cause := stoppedCause
  io.trap_value := stoppedValue

  // 0 redirect after a wrong or missing prediction, 1 of those JALR, 2 of
  // those conditional, 3 replay for an absent line, 4 restart behind a word
  // (forced or word access), 5 A waits for an operand, 6 A waits behind
  // XEA32, 7 X holds XEA32, 8 X holds multiply/divide, 9 A empty, 10 decode
  // prediction, 11 fetch rewind, 12 X occupied, 13 XEA32 committed, 14
  // guest translation in P, 15 replay of a load that passed a store.
  val plain = xRedirect && !(replay || serviceEnter || forced || xSlow)
  io.events := Cat(xLeaves && replay && xPassed, pGo && (P.segmented || P.xtlook), effect && xEa, xValid,
    front.io.events, !aValid && live, xValid && X.muldiv, xValid && xEa,
    aValid && olderEa && !aInfo,
    aValid && ((A.needA && !okA) || (A.needB && !okB)),
    xRedirect && (forced || xSlow) && !replay && !serviceEnter,
    xLeaves && replay && !xPassed, plain && conditional, plain && X.is(0x67), plain || redo)
}
