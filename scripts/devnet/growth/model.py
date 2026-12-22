"""Single-validator disk model from sizes.csv (compacted bytes) and the 3-year pruning simulation."""
FULL_BLOCK=6486; TX_PERM,TX_SIG=4130,3970; ESC_PERM,ESC_SIG=4950,5250; RC_PERM,RC_FULL=16700,24800; RC_SIG=RC_FULL-RC_PERM
TASK_SIG=ESC_SIG+RC_SIG; DAY=86400; WIN=7*DAY
IDLE={1:3090,2:2551,6:2201,12:2130,24:2088,36:2070}
# After settlement (schema 5): one archive chain with every epoch settled, 599 blocks, 2300 paid tasks,
# 98 refunded escrows, 36 setup transactions. The signature share is the e2c35ff value: nothing about
# signatures changed since.
SETTLED=66850816; IDLE_BLOCK=3268608/496
TASK_FULL=(SETTLED-599*IDLE_BLOCK-36*(TX_PERM+TX_SIG)-98*(ESC_PERM+ESC_SIG))/2300
TASK_PERM=round(TASK_FULL-TASK_SIG,-2)
# holdout at e2c35ff: mixed load, not used for the fit, records never deleted
esc=13143+25725*2; tr=25843+25856*2; kept=(51659+51581/3)/2
pred=41.69e6+tr*TX_PERM+esc*ESC_PERM+13174*RC_PERM+kept*(TX_SIG+ESC_SIG)
print(f"holdout predicted {pred/1e6:.0f} MB, measured 1213 MB, error {pred/1213468672*100-100:+.1f}%")
print(f"task: {TASK_FULL:.0f} B with signatures, {TASK_PERM:.0f} B permanent, {TASK_SIG} B signatures")
rates=[0,1,5,7,74,280]; print("months",*[f"{r}/s" for r in rates],sep="\t")
for m,b in IDLE.items():
    t=m*30.4375*DAY; row=[(WIN*FULL_BLOCK+(t-WIN)*b+r*t*TASK_PERM+r*WIN*TASK_SIG)/1e9 for r in rates]
    print(m,*[f"{x:.0f} GB" if x<1000 else f"{x/1000:.1f} TB" for x in row],sep="\t")
