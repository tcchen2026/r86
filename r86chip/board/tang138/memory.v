// The CPU and the stopped-machine monitor take turns owning SDRAM.
// CPU transfers are whole 32-byte lines. Monitor addresses count sectors.
module tang_memory #(parameter integer ADDR_BITS = 25)(
    input clk, input reset, input running,
    input request, input [7:0] op, input [15:0] sector, input [16:0] count,
    output complete, output idle,
    output [6:0] get_index, input [31:0] get_word,
    output put, output [6:0] put_index, output [31:0] put_word,
    input valid, output ready, input [31:0] addr, input wr, input [7:0] beats,
    input wvalid, output wready, input [31:0] wdata, input [3:0] mask,
    output rsp, output [31:0] data, output last, output error,
    output active, output reg write, output reg [19:0] line,
    output reg [255:0] buffer_data, input done, input rvalid, input [31:0] rdata
);
    localparam IDLE=0, GATHER=1, SDRAM=2, ACK=3, NEXT=4;
    reg [2:0] state;
    reg [2:0] beat;
    reg [19:0] remaining;
    reg bad;
    // Send the eight words straight to the cache or monitor.
    // A rejected line still returns eight error beats.
    wire word = state==SDRAM && !write && (rvalid || bad);
    wire finished = state==ACK || (word && beat==7);
    assign idle = state==IDLE;
    assign ready = running && idle;
    assign wready = running && state==GATHER;
    assign rsp = running && (word || state==ACK);
    assign data = bad ? 0 : rdata;
    assign last = finished;
    assign error = bad;
    assign active = state==SDRAM && !bad;
    assign complete = !running && finished && remaining==0;
    assign put = !running && word;
    assign put_index = {line[3:0],beat};
    assign put_word = data;
    // Prefetch the following word from synchronous monitor RAM.
    assign get_index = {line[3:0],state==GATHER ? beat+3'd1 : 3'd0};
    wire [31:0] incoming = running ? wdata : op==3 ? 0 : get_word;

    always @(posedge clk) begin
        if (reset) state <= IDLE;
        else case (state)
            IDLE: begin
                beat <= 0;
                if (ready && valid) begin
                    bad <= |addr[31:ADDR_BITS] || |addr[4:0] || beats!=7;
                    line <= addr[24:5];
                    write <= wr;
                    state <= wr ? GATHER : SDRAM;
                end else if (request && !running) begin
                    bad <= 0;
                    line <= {sector,4'b0};
                    remaining <= {count[15:0],4'b0}-1'b1;
                    write <= op!=1;
                    state <= NEXT;
                end
            end
            NEXT: begin
                beat <= 0;
                state <= write ? GATHER : SDRAM;
            end
            GATHER: if (!running || wvalid) begin
                if (running && mask!=15) bad <= 1;
                buffer_data <= {incoming,buffer_data[255:32]};
                beat <= beat + 1'b1;
                if (beat==7) state <= SDRAM;
            end
            SDRAM: begin
                if (write && (done || bad)) state <= ACK;
                if (word) beat <= beat + 1'b1;
            end
            ACK: state <= IDLE;
            default: state <= IDLE;
        endcase
        if (!reset && finished) begin
            state <= IDLE;
            if (!running && remaining!=0) begin
                remaining <= remaining-1'b1;
                line <= line+1'b1;
                state <= NEXT;
            end
        end
    end
endmodule
