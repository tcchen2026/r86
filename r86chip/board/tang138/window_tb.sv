// Replay a checked PC window on a Tang RAM path. The host supplies
// the recorded MMIO stream and sees the SDRAM contents after cache drain.
// This model checks commands and beats. It has no sub-clock pin delays.
module tang_window #(parameter integer MHZ = 60)(
    input clock, reset, io_sync,
    output io_synced, io_trap, io_retire_valid,
    output [31:0] io_trap_pc,
    output [3:0] io_trap_cause,
    output [15:0] io_events,
    output io_dev_valid,
    output [31:0] io_dev_addr, io_dev_wdata,
    output [3:0] io_dev_wstrb,
    input io_dev_ready, io_dev_error,
    input [31:0] io_dev_rdata,
    output io_ram_req_valid, io_ram_req_ready, io_ram_req_bits_write,
    output [31:0] io_ram_req_bits_address,
    output [7:0] io_ram_req_bits_beats
);
    wire io_ram_w_valid, io_ram_w_ready, io_ram_rsp_valid;
    wire io_ram_rsp_bits_last, io_ram_rsp_bits_error;
    wire [31:0] io_ram_w_bits_data, io_ram_rsp_bits_data;
    wire [3:0] io_ram_w_bits_strobes;
    r86_system cpu(.io_trap_value(), .io_retire_pc(), .io_retire_word(),
        .io_retire_bank(), .io_retire_write(), .io_retire_rd(), .io_retire_value(), .*);

    wire active, write, done, returned, initialized;
    wire [19:0] line;
    wire [255:0] send;
    wire [31:0] back;
`ifdef R86_NANO20K
    localparam BITS = 23, WIDTH = 32, ROW = 11, COL = 8;
`else
    localparam BITS = 25, WIDTH = 16, ROW = 13, COL = 9;
`endif
    tang_memory #(.ADDR_BITS(BITS)) path(
        clock,reset,!reset,1'b0,8'd0,16'd0,17'd0,,,,32'd0,,,,
        io_ram_req_valid,io_ram_req_ready,io_ram_req_bits_address,io_ram_req_bits_write,
        io_ram_req_bits_beats,io_ram_w_valid,io_ram_w_ready,io_ram_w_bits_data,
        io_ram_w_bits_strobes,io_ram_rsp_valid,io_ram_rsp_bits_data,io_ram_rsp_bits_last,
        io_ram_rsp_bits_error,active,write,line,send,done,returned,back);

    // The board initializes SDRAM while the CPU is still held.
    reg [3:0] init = 0;
    always @(posedge clock) begin
        init <= {init[2:0],1'b1};
        if (!reset && !initialized) $fatal(1,"premature start");
    end
    wire sd_clk, cs, ras, cas, we;
    wire [1:0] bank;
    wire [WIDTH/8-1:0] mask;
    wire [ROW-1:0] a;
    tri [WIDTH-1:0] dq;
`ifdef R86_NANO20K
    wire cke;
    nano_sdram #(.MHZ(MHZ)) controller(
        clock,!init[3],active,write,line[17:0],send,done,returned,back,initialized,
        sd_clk,cke,cs,ras,cas,we,bank,a,mask,dq);
`else
    tang_sdram #(.MHZ(MHZ)) controller(
        clock,!init[3],active,write,line,send,done,returned,back,initialized,
        sd_clk,cs,ras,cas,we,bank,a,mask,dq);
`endif

    reg [WIDTH-1:0] ram [0:(1<<(ROW+COL+2))-1] /* verilator public_flat_rw */;
    reg [WIDTH-1:0] data;
    reg drive = 0;
    assign dq = drive ? data : 'z;
    integer row = -1, base, index;
    integer reads = 0, writes = 0, gap = 0, refreshes = 0;
    reg pending = 0, configured = 0;
    always @(posedge sd_clk) begin
        drive <= 0;
        if (configured) begin
            gap = gap + 1;
            if (gap > MHZ * 1000 / 128) $fatal(1,"refresh overdue");
        end
        // Each controller chooses its sampling edge relative to SDRAM CLK.
        if (pending) begin
            if (reads != 0 || writes != 0) $fatal(1,"overlapping bursts");
            reads = 8;
            index = base;
            pending = 0;
        end
        if (reads != 0) begin
            if (mask != 0) $fatal(1,"masked read");
            drive <= 1;
            data <= ram[index];
            reads = reads - 1;
            index = index + 1;
        end
        case ({cs,ras,cas,we})
            4'b0010: row = -1;
            4'b0001: begin
                if (row != -1 || reads != 0 || writes != 0) $fatal(1,"early refresh");
                gap = 0;
                refreshes = refreshes + 1;
            end
            4'b0000: begin
                if (a != 35 || bank != 0 || refreshes < 8) $fatal(1,"bad mode");
                configured = 1;
            end
            4'b0011: begin
                if (!configured || row != -1 || reads != 0 || writes != 0) $fatal(1,"bad ACT");
                row = {bank,a};
            end
            4'b0100,4'b0101: begin
                if (row < 0 || bank != row[ROW+1:ROW] || a[2:0] != 0 || writes != 0 || pending != 0)
                    $fatal(1,"bad column access");
                base = {row[ROW+1:0],a[COL-1:0]};
                if (we) pending = 1;
                else begin index = base; writes = 8; end
                if (a[10]) row = -1;
            end
            4'b0111: ;
            default: $fatal(1,"unexpected SDRAM command");
        endcase
        if (writes != 0) begin
            if (mask != 0 || drive) $fatal(1,"invalid write");
            ram[index] = dq;
            index = index + 1;
            writes = writes - 1;
        end
    end
endmodule

module ODDR(input CLK, D0, D1, TX, output Q0, Q1);
    assign Q0 = CLK ? D0 : D1;
    assign Q1 = TX;
endmodule
