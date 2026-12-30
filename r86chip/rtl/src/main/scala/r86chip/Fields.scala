package r86chip

import chisel3._
import chisel3.util._

// Fields and memory-word classification of one instruction word, wherever in
// the pipeline it currently is. Pure wiring; rv32.rs defines the encodings.
class Fields(w: UInt, links: Bool) {
  val opcode = w(6, 0)
  val f3 = w(14, 12)
  val f7 = w(31, 25)
  val rd = w(11, 7)
  val rs1 = w(19, 15)
  val rs2 = w(24, 20)
  val immI = Cat(Fill(20, w(31)), w(31, 20))
  val immS = Cat(Fill(20, w(31)), w(31, 25), w(11, 7))
  val immB = Cat(Fill(19, w(31)), w(31), w(7), w(30, 25), w(11, 8), 0.U(1.W))
  val immJ = Cat(Fill(11, w(31)), w(31), w(19, 12), w(20), w(30, 21), 0.U(1.W))
  val immU = Cat(w(31, 12), 0.U(12.W))
  def is(code: Int): Bool = opcode === code.U

  // Bank-1 guest words share the existing memory, status and budget units.
  // Without bank 1 all three forms fall through to the illegal opcode
  // case. Do not route their register selectors into the ordinary path.
  val gld = links && w(1, 0) === 1.U
  val glink = links && w(1, 0) === 2.U
  val gcmp = links && w(1, 0) === 0.U
  val guestLink = glink || gcmp
  val cmpLeft = Cat(1.U(2.W), w(17, 15))
  val cmpRight = Cat(w(23, 22) === 1.U, w(23, 20))
  val indexed = gld && w(18)
  val container = Cat(1.U(2.W), w(9, 7))
  val base = Cat(0.U(1.W), w(19), w(17, 15))
  val index = Cat(1.U(2.W), w(14, 12))
  val lane = w(11, 10)
  val operation = w(4, 2)
  val discard = w(5)
  val copyLane = operation === 7.U
  val readLegal = !discard || operation(2, 1) === 2.U
  val linkOffset = Mux(gcmp,
    Cat(Fill(16, w(31)), w(31, 24), w(14), w(6, 2), 0.U(2.W)),
    Cat(Fill(10, w(31)), w(31, 20), w(14, 12), w(6, 2), 0.U(2.W)))

  // Guest memory words. 0x5b: offset in rs1, segment in funct7 (or rs2).
  // 0x07/0x27 load/store through DS and 0x47/0x77 through SS with the RV I/S
  // displacement; they may be unaligned inside a page. Displacement loads:
  // funct3 0/1 sign-extended byte/word, 2 dword, 4/5 zero-extended, 3/6/7
  // dword/byte/word with write intent. Displacement stores with funct3 bit 2
  // also write the offset back to rs1. XPUSHRET is 0x77 funct3 7.
  val guestOld = is(0x5b)
  val guestLoadD = is(0x07) || is(0x47)
  val guestStoreD = is(0x27) || is(0x77)
  val probe = is(0x53) && (f3 === 5.U || f3 === 6.U)
  val guestMemory = guestOld || guestLoadD || guestStoreD || gld
  // XPROBE uses the guest address path but cannot request a cache fill,
  // touch the device port or enter the guest service.
  val segmented = guestMemory || probe
  val nativeMemory = is(0x03) || is(0x23)
  val windowLoad = is(0x53) && f3 === 7.U
  val memory = guestMemory || nativeMemory || windowLoad
  val store = is(0x23) || (guestOld && f3(2)) || guestStoreD
  val guestFetch = guestOld && f7(4)
  val guestRmw = Mux(guestOld, f7(3), guestLoadD && (f3 === 3.U || f3(2, 1) === 3.U))
  val guestSigned = guestLoadD && f3(2, 1) === 0.U
  val guestUpdate = guestStoreD && f3(2)
  val pushRet = is(0x77) && f3 === 7.U
  val guestSpan = !guestOld || (guestFetch && f7(5))
  val guestWidth = Mux(gld, Mux(lane(1), 0.U, Mux(lane(0), 1.U, 2.U)), Mux(guestLoadD,
    Mux(f3(2) || !f3(1), Cat(0.U(1.W), f3(0)), 2.U(2.W)), Mux(pushRet, 2.U(2.W), f3(1, 0))))
  val guestRegisterSegment = (guestOld && f7(6)) || (probe && f7(2, 0) === 6.U)
  // Only 0x53 and 0x5b supply a segment field. The initial read is
  // ignored when A still needs to select a segment by register.
  val initialSegment = Mux(!gld && opcode(6, 4) === 5.U, f7(2, 0), Cat(1.U(2.W), !opcode(6)))
  def guestSegment(b: UInt): UInt = Mux(guestRegisterSegment, b(2, 0), initialSegment)
  val guestRequired = Mux(store, 2.U(3.W),
    Mux(guestFetch, 4.U(3.W), Mux(guestRmw, 3.U(3.W), 1.U(3.W))))
  val displacement = Mux(gld,
    Mux(indexed, Cat(Fill(22, w(31)), w(31, 22)), Cat(Fill(17, w(31)), w(31, 20), f3)),
    Mux(guestOld || probe, 0.U(32.W), Mux(pushRet, "hfffffffc".U(32.W), Mux(opcode(5), immS, immI))))
  val xtlook = is(0x2b) && f3 === 0.U
  val window = is(0x53) && !probe
  val recall = window && f3 === 0.U && f7 === 1.U
  val windowRead = window && !recall && (f3 <= 2.U || windowLoad)
  val xjt = links && is(0x6b) && f3 === 0.U
  val ea = is(0x7b) && f3 === 0.U
  val muldiv = is(0x33) && f7 === 1.U
  val zba = is(0x33) && f7 === "h10".U
  // The common Zbb extensions use M forwarding. The remaining Zbb/Zbs
  // words use both X operands and finish like other late ALU operations.
  val rvZeroHalf = is(0x33) && f7 === 4.U && f3 === 4.U && rs2 === 0.U
  val rvSign = is(0x13) && f3 === 1.U && w(31, 21) === "h302".U
  val rvRotate = f7 === "h30".U && ((is(0x33) && f3(1, 0) === 1.U) || (is(0x13) && f3 === 5.U))
  val rvBitLate = rvRotate || (is(0x33) && (
    (f7 === "h20".U && (f3 === 4.U || f3 >= 6.U)) ||
    (f7 === 5.U && f3(2)))) ||
    (is(0x13) && ((f3 === 1.U && f7 === "h30".U && rs2 <= 2.U) ||
      (f3 === 5.U && (w(31, 20) === "h287".U || w(31, 20) === "h698".U)))) ||
    ((is(0x33) || is(0x13)) && (
      (f3 === 5.U && f7 === "h24".U) ||
      (f3 === 1.U && (f7 === "h14".U || f7 === "h24".U || f7 === "h34".U))))
  val xalui = is(0x1b)
  val incdec = xalui && f3 === 7.U
  // Width of the access in the low two bits; native words use funct3.
  val accessWidth = Mux(probe, f7(4, 3), Mux(guestMemory, guestWidth, f3(1, 0)))
  val probeFetch = Mux(segmented, guestFetch, w(23, 22) === 2.U)
  val probeRequired = Mux(segmented, Mux(probe, Cat(0.U(1.W),f3(1, 0)), guestRequired),
    MuxLookup(w(23, 22), 1.U(3.W))(Seq(
      0.U -> 1.U(3.W), 1.U -> 2.U(3.W), 2.U -> 4.U(3.W), 3.U -> 3.U(3.W))))
  val probeWidth = Mux(segmented, accessWidth, w(21, 20))

  // Register written when the word commits normally (XEA32 only on a hit).
  val writes = probe || windowRead || recall || Seq(0x37, 0x17, 0x6f, 0x67, 0x13, 0x33, 0x03, 0x1b, 0x3b).map(is).reduce(_ || _) ||
    (is(0x0b) && f3 =/= 4.U) || (is(0x2b) && (f3 === 0.U || (f3 === 7.U && f7 === 1.U))) ||
    (guestMemory && (!store || guestUpdate) && !(gld && discard)) || (links && is(0x6b) && f3 === 6.U) ||
    (is(0x7b) && ((links && f3 >= 6.U) || f3 <= 1.U))
  val dest = Mux(gld, container, Mux(guestUpdate, rs1, rd))
  // XBLW and XBSW address memory through the active bank. Only the
  // transferred data register belongs to the parked bank.
  val crossWrite = links && ((is(0x7b) && f3 === 7.U) || (is(0x03) && f3 === 6.U))
  val crossStore = links && is(0x23) && f3 === 6.U

  // Results the address stage can produce: constants, the link value, and
  // add/subtract/logic on full registers (RV, Zba, and the dword forms of
  // XALU/XALUI whose value does not depend on status). Status, where the
  // word defines any, is still computed at commit.
  val rvLogic = (is(0x13) || (is(0x33) && f7 === 0.U)) && (f3 === 0.U || f3 === 4.U || f3 >= 6.U)
  val rvSub = is(0x33) && f7 === "h20".U && f3 === 0.U
  val zbaOk = zba && (f3 === 2.U || f3 === 4.U || f3 === 6.U)
  val xKind = Mux(xalui, f3, f7(2, 0))
  val xPlain = (xalui || (is(0x0b) && f3 === 0.U && !f7(6) && !f7(4))) &&
    (xKind === 0.U || xKind === 1.U || xKind >= 4.U) && (xalui || xKind =/= 7.U)
  val earlyConstant = is(0x37) || is(0x17) || is(0x6f) || is(0x67)
  val early = earlyConstant || rvLogic || rvSub || zbaOk || xPlain
  val earlyUsesB = is(0x33) || is(0x0b)
  // 0 add, 1 or, 2 and, 3 xor, 4 subtract.
  val earlyKind = Mux(rvSub, 4.U(3.W), Mux(zbaOk, 0.U(3.W),
    Mux(xPlain, MuxLookup(xKind, 0.U(3.W))(Seq(1.U -> 1.U(3.W), 4.U -> 2.U(3.W), 5.U -> 4.U(3.W), 6.U -> 3.U(3.W))),
      MuxLookup(f3, 0.U(3.W))(Seq(4.U -> 3.U(3.W), 6.U -> 1.U(3.W), 7.U -> 2.U(3.W))))))
  // Only a displaced JALR needs its base in A for the target adder.
  val jr = is(0x67) && immI === 0.U
  val needA = memory || xtlook || xjt || is(0x53) || (is(0x67) && !jr)
  val needB = guestRegisterSegment
}
