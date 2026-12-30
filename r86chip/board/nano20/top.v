// Tang Nano 20K. Gowin routes the named SDRAM ports inside the package.
module top(
    input clk_in, input uart_rx, output uart_tx,
    output [3:0] tmds_p, tmds_n,
    output O_sdram_clk, O_sdram_cke, O_sdram_cs_n,
    output O_sdram_ras_n, O_sdram_cas_n, O_sdram_wen_n,
    output [1:0] O_sdram_ba, output [10:0] O_sdram_addr,
    output [3:0] O_sdram_dqm, inout [31:0] IO_sdram_dq
);
    localparam MHZ = 60;
    wire clk,locked,lock_stage;
    rPLL #(.FCLKIN("27"), .IDIV_SEL(8), .FBDIV_SEL(19), .ODIV_SEL(16),
           .DYN_IDIV_SEL("false"), .DYN_FBDIV_SEL("false"), .DYN_ODIV_SEL("false"),
           .CLKFB_SEL("internal"), .DEVICE("GW2AR-18C")) clock_gen(
        .CLKIN(clk_in), .CLKOUT(clk), .LOCK(locked),
        .CLKOUTP(), .CLKOUTD(), .CLKOUTD3(),
        .RESET(1'b0), .RESET_P(1'b0), .CLKFB(1'b0),
        .FBDSEL(6'd0), .IDSEL(6'd0), .ODSEL(6'd0),
        .PSDA(4'd0), .DUTYDA(4'd0), .FDLY(4'hf));
    DFF lock_meta(.D(locked),.CLK(clk),.Q(lock_stage));
    reg [15:0] powerup = 0;
    always @(posedge clk) powerup <= {powerup[14:0],lock_stage};
    wire reset = !powerup[15];

    wire sd_ready,sd_start,sd_write,sd_done,sd_valid;
    wire [19:0] line;
    wire [255:0] sd_in;
    wire [31:0] sd_out;
    localparam ADDR_BITS = 23;
    localparam [31:0] SIGNATURE = 32'h4e363852;
    wire video_ready;
    wire [511:0] video_status;
    `define NANO_DVI
    `include "monitor.vh"
    `undef NANO_DVI

    // 27 MHz x 12, 648 MHz VCO. The dedicated divider keeps the
    // serializer clock and the 64.8 MHz pixel clock phase related.
    wire video_source,fast,pixel,video_lock,video_stage;
    rPLL #(.FCLKIN("27"),.IDIV_SEL(0),.FBDIV_SEL(11),.ODIV_SEL(2),
           .CLKFB_SEL("internal"),.DEVICE("GW2AR-18C")) video_pll(
        .CLKIN(clk_in),.CLKOUT(video_source),.LOCK(video_lock),
        .CLKOUTP(),.CLKOUTD(),.CLKOUTD3(),
        .RESET(1'b0),.RESET_P(1'b0),.CLKFB(1'b0),
        .FBDSEL(6'd0),.IDSEL(6'd0),.ODSEL(6'd0),
        .PSDA(4'd0),.DUTYDA(4'd0),.FDLY(4'hf));
    // Release the divider and all serializers while their shared HCLK
    // is stopped. DHCEN opens five core clocks later (active low).
    DFF video_meta(.D(video_lock),.CLK(clk),.Q(video_stage));
    reg [7:0] gate = 0;
    always @(posedge clk) gate <= reset ? 0 : {gate[6:0],video_stage};
    DHCEN enable_lanes(.CLKIN(video_source),.CE(!gate[7]),.CLKOUT(fast));
    CLKDIV #(.DIV_MODE("5")) divider(.HCLKIN(fast),.CLKOUT(pixel),
        .RESETN(gate[2]),.CALIB(1'b0));
    reg [15:0] pixel_start = 0;
    always @(posedge pixel) pixel_start <= {pixel_start[14:0],gate[7]};
    wire preset = !pixel_start[15];
    wire [9:0] blue,green,red;
    nano_serializer lanes(pixel,fast,!gate[2],blue,green,red,tmds_p,tmds_n);

    // Keep the grant across a refresh and until the last return beat.
    // An urgent refill may precede the next CPU burst, never interrupt it.
    wire fetch,urgent,done,valid;
    wire [17:0] video_line;
    reg busy,video;
    wire select_video = busy ? video : fetch && (urgent || !sd_start);
    wire start = sd_start || select_video;
    always @(posedge clk) begin
        if (reset || done) busy <= 0;
        else if (!busy && start) begin
            busy <= 1;
            video <= select_video;
        end
    end
    assign sd_done = done && !video;
    assign sd_valid = valid && !video;
    nano_video scan(clk,reset,pixel,preset,uploading,
        video_write,dev_addr[2],dev_data,video_ready,
        fetch,urgent,video_line,valid && video,sd_out,
        sd_start && select_video,video_status,blue,green,red);
    nano_sdram #(.MHZ(MHZ)) ram(
        clk,reset,start,sd_write && !select_video,select_video ? video_line : line[17:0],
        sd_in,done,valid,sd_out,sd_ready,
        O_sdram_clk,O_sdram_cke,O_sdram_cs_n,O_sdram_ras_n,O_sdram_cas_n,O_sdram_wen_n,
        O_sdram_ba,O_sdram_addr,O_sdram_dqm,IO_sdram_dq);
endmodule
