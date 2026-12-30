set base [pwd]
create_project -name project -dir [pwd] -pn GW5AST-LV138PG484AC1/I0 -device_version C
create_ipc -name clock_plladv -module_name TangClock -language Verilog -dir .
set_property -dict {CONFIG.CLKIN_FREQ 50 CONFIG.CLKOUT0_FREQ 60 CONFIG.LOCK_EN true CONFIG.PLL_INIT_CLK_FREQ 50} [get_ips TangClock]
generate_target [get_ips TangClock]
set_option -top_module top
set_option -verilog_std v2001
set_option -gen_text_timing_rpt 1
set_option -global_freq 60
set_option -output_base_name console
foreach src {top.v memory.v disk.v sdram.v link.v uart.v r86_system.v r86_ram.v console.cst console.sdc} { add_file [file join $base $src] }
set_option -replicate_resources 1
set_option -gen_posp 1
set_option -ireg_in_iob 1
set_option -oreg_in_iob 1
set_option -ioreg_in_iob 1
set_option -place_option 2
set_option -route_option 2
run all
