// Match firmware/pc.rs. Only the next consecutive LBA can consume another
// sector from a FEED packet. A write or flush discards the unused suffix.
module tang_disk(
    input clk, input reset,
    input valid, input [31:0] addr, input [3:0] strobes, input [31:0] data,
    output ready, output error,
    output reg [2:0] state, output reg [31:0] lba, output reg [9:0] index,
    output put, input accept, input [2:0] extra, output reg [2:0] hits
);
    localparam IDLE=0, READ=1, WRITE=2, FLUSH=3, DELIVER=4, COLLECT=5;
    reg [2:0] left;
    wire is_cmd = addr[31:4]==28'h8000000 && addr[1:0]==0 && strobes==15;
    wire is_data = addr==32'h8000000c;
    assign ready = state==IDLE || state==DELIVER || state==COLLECT;
    assign error = state==IDLE ? !(is_cmd && (addr[3:2]<2 || (addr[3:2]==2 && data==0))) :
                   !is_data || strobes!=(state==COLLECT ? 4'hf : 4'h0);
    assign put = valid && state==COLLECT && !error;
    always @(posedge clk) begin
        if (reset) begin
            state <= IDLE;
            index <= 0;
            lba <= 0;
            left <= 0;
            hits <= 0;
        end else if (accept) begin
            state <= state==READ ? DELIVER : IDLE;
            left <= state==READ ? extra : 0;
            hits <= 0;
        end else if (valid && ready && !error) begin
            if (state==IDLE) begin
                if (addr[3:2]==0 && left!=0 && data==lba+1'b1) begin
                    state <= DELIVER;
                    left <= left-1'b1;
                    hits <= hits+1'b1;
                end else begin
                    index <= 0;
                    left <= 0;
                    case (addr[3:2])
                        0: state <= READ;
                        1: state <= COLLECT;
                        2: state <= FLUSH;
                    endcase
                end
                lba <= data;
            end else begin
                index <= index+1'b1;
                if (&index[6:0]) state <= state==DELIVER ? IDLE : WRITE;
            end
        end
    end
endmodule
