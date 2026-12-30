// Memory technology boundaries for the guest tables. Storage is not reset.

// The write port owns its physical row. A concurrent reader must check
// read_valid. Gowin UG285 and UG300 forbid same-row access even when
// the consumer would discard the read.
module r86_blockram #(
    parameter integer ADDR = 10,
    parameter integer WIDTH = 40
) (
    input  wire             clk,
    input  wire [ADDR-1:0]  read_addr,
    output wire [WIDTH-1:0] read_data,
    input  wire             write_enable,
    input  wire [ADDR-1:0]  write_addr,
    input  wire [WIDTH-1:0] write_data,
    input  wire             read_enable,
    output reg              read_valid
);
    // Up to four low bits select columns within a physical row. Put
    // distant logical entries together so adjacent accesses can overlap.
    wire [ADDR-1:0] rd, wr;
    generate
        if (ADDR > 4) begin
            assign rd = {read_addr[ADDR-5:0], read_addr[ADDR-1:ADDR-4]};
            assign wr = {write_addr[ADDR-5:0], write_addr[ADDR-1:ADDR-4]};
        end else begin
            assign rd = read_addr;
            assign wr = write_addr;
        end
    endgenerate
    always @(posedge clk)
        read_valid <= read_enable;

`ifdef R86_GOWIN_ROWS
    // One narrow item per 16-bit row on GW2AR. In particular, clearing
    // a dirty bit at refill may not disturb any other set in that way.
    generate if (ADDR <= 10 && WIDTH <= 4) begin : row
        wire [9:0] r = read_addr;
        wire [9:0] w = write_addr;
        wire [31:0] q;
        SDPB #(.READ_MODE(1'b0), .BIT_WIDTH_0(16), .BIT_WIDTH_1(16),
               .RESET_MODE("SYNC")) ram (
            .CLKA(clk), .CEA(write_enable), .RESETA(1'b0), .BLKSELA(3'b0),
            .CLKB(clk), .CEB(read_enable), .RESETB(1'b0), .BLKSELB(3'b0),
            .OCE(1'b1), .ADA({w, 4'b0011}), .ADB({r, 4'b0000}),
            .DI({{(32-WIDTH){1'b0}}, write_data}), .DO(q));
        assign read_data = q[WIDTH-1:0];
    end else begin : inferred
`endif
    (* ram_style = "block" *) reg [WIDTH-1:0] words [0:(1<<ADDR)-1];
    reg [WIDTH-1:0] q;
    assign read_data = q;
    always @(posedge clk) begin
        if (write_enable) words[wr] <= write_data;
        if (read_enable) q <= words[rd];
`ifdef R86_POISON_COLLISIONS
        else q <= {WIDTH{1'bx}};
        if (read_enable && write_enable && (rd >> 4) == (wr >> 4))
            $fatal(1, "concurrent read and write of one block RAM row");
`endif
    end
`ifdef R86_GOWIN_ROWS
    end endgenerate
`endif
endmodule

// Asynchronous-read 1R1W distributed RAM.
module r86_lutram #(
    parameter integer ADDR = 6,
    parameter integer WIDTH = 36
) (
    input  wire             clk,
    input  wire [ADDR-1:0]  read_addr,
    output wire [WIDTH-1:0] read_data,
    input  wire             write_enable,
    input  wire [ADDR-1:0]  write_addr,
    input  wire [WIDTH-1:0] write_data
);
    (* ram_style = "distributed" *) reg [WIDTH-1:0] words [0:(1<<ADDR)-1]
        /* synthesis syn_ramstyle = "distributed_ram" */;
    always @(posedge clk)
        if (write_enable) words[write_addr] <= write_data;
    assign read_data = words[read_addr];
endmodule
